#!/usr/bin/env bash
#
# Picture acceptance: a picture opened from the command line and previewed in
# the picker is drawn sharp on kitty, and drawn in half-blocks where the
# terminal cannot show pictures (kitty behind tmux, and tmux alone).
#
# The fixture is 64x64 pixels in four flat quadrants, red, green, blue and
# white, made with:
#
#   magick -size 32x32 xc:red xc:lime +append \
#       \( -size 32x32 xc:blue xc:white +append \) -append \
#       -strip -define png:exclude-chunks=date,time quadrants.png
#
# The kitty legs run kitty under Xvfb and record every byte kitty is sent
# (`--dump-bytes`): `--dump-commands` writes no line for a graphics command.
# A placement's id encodes the cell it starts on (`paint::image::placement_id`),
# so the placement command alone gives the cells the picture covers, and
# kitty's cell size gives their pixels. view sends every graphics command
# with `q=2`, so kitty writes no reply to read, and the sampled pixels are
# the proof that a picture arrived.
#
# Linux only, since kitty is driven under Xvfb. A leg whose tools are
# missing skips with a line naming the first one.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd -- "$SCRIPT_DIR/../.." && pwd)
# shellcheck source=scripts/acceptance/artifacts.sh
. "$SCRIPT_DIR/artifacts.sh"
VIEW_BIN=${VIEW_BIN:-$TARGET_ROOT/release/view}
FIXTURE=$SCRIPT_DIR/fixtures/image/quadrants.png
CAP_SH=$REPO_ROOT/scripts/dogfood/cap.sh

# The quadrants in reading order, and how far a sampled pixel may stray from
# each: a sharp picture is the fixture scaled, a half-block cell is a colour
# view chose for two pixel rows.
QUADRANTS="255,0,0 0,255,0 0,0,255 255,255,255"
SHARP_TOLERANCE=8
HALF_BLOCK_TOLERANCE=24

POLL=0.2
WAIT_SECS=20
# kitty draws a picture only on a render after the one that first meets its
# cells, and view writes the renders that make up for it up to 2 s after the
# frame, so a shot taken sooner can read a picture kitty has not drawn yet.
SETTLE_SECS=3

ROOT=""
XVFB_PID=""
DISPLAY_NAME=""
TMUX_SOCKET=""
CURRENT_LEG=startup
DUMP_DIR=$(dump_dir view-image)

cleanup() {
    local code=$?
    reap_views || code=1
    if [ -n "$TMUX_SOCKET" ]; then
        tmux -S "$TMUX_SOCKET" kill-server 2>/dev/null || true
    fi
    stop_kitty
    if [ -n "$ROOT" ]; then
        rm -rf "$ROOT"
    fi
    if [ "$code" -eq 0 ] || [ -z "$(ls -A "$DUMP_DIR" 2>/dev/null)" ]; then
        rm -rf "$DUMP_DIR"
    else
        printf '      evidence kept in %s\n' "$DUMP_DIR" >&2
    fi
    exit "$code"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

fail() {
    printf 'FAIL [%s]: %s\n' "$CURRENT_LEG" "$1" >&2
    if [ -n "$ROOT" ]; then
        local f
        for f in "$ROOT"/*.png "$ROOT"/kitty.bytes "$ROOT"/kitty.log "$ROOT"/view.log "$ROOT"/*.ansi; do
            [ -f "$f" ] && cp "$f" "$DUMP_DIR/$CURRENT_LEG.${f##*/}"
        done
        printf '      shots and logs: %s/%s.*\n' "$DUMP_DIR" "$CURRENT_LEG" >&2
    fi
    return 1
}

magick_cmd() {
    if command -v magick >/dev/null 2>&1; then
        magick "$@"
    else
        convert "$@"
    fi
}

# Xvfb, kitty and everything under them, by the pid this script started.
stop_kitty() {
    [ -n "$XVFB_PID" ] || return 0
    local pid pids=() kids=()
    read -r -a kids <<<"$(pgrep -P "$XVFB_PID" | tr '\n' ' ' || true)"
    for pid in ${kids[@]+"${kids[@]}"}; do
        read -r -a pids <<<"$(pgrep -P "$pid" | tr '\n' ' ' || true)"
        kill ${pids[@]+"${pids[@]}"} 2>/dev/null || true
    done
    kill ${kids[@]+"${kids[@]}"} "$XVFB_PID" 2>/dev/null || true
    wait "$XVFB_PID" 2>/dev/null || true
    XVFB_PID=""
}

# A fresh root holding a config of nobody's: the legs read what view draws
# for a picture, and a plugin's window over it would be read as view's.
new_root() {
    if [ -n "$ROOT" ]; then
        rm -rf "$ROOT"
    fi
    ROOT=$(mktemp -d "$(scratch_root)/view-image-XXXXXX") || {
        ROOT=""
        fail "could not make a scratch root under $(scratch_root)"
        return 1
    }
    mkdir -p "$ROOT/cfg/view" "$ROOT/cfg/nvim" "$ROOT/data" "$ROOT/state" \
        "$ROOT/cache" "$ROOT/work" &&
        : >"$ROOT/cfg/nvim/init.lua" &&
        cp "$FIXTURE" "$ROOT/work/quadrants.png" || {
        fail "could not lay out the scratch root $ROOT"
        return 1
    }
}

# Skips the calling leg, naming the first of the tools this host lacks.
needs() {
    local tool
    for tool in "$@"; do
        case "$tool" in
        (magick) command -v magick >/dev/null 2>&1 || command -v convert >/dev/null 2>&1 ;;
        (*) command -v "$tool" >/dev/null 2>&1 ;;
        esac || {
            skip "needs $tool"
            return 1
        }
    done
}

# kitty under Xvfb at 10 pt, every byte it is sent kept in kitty.bytes,
# running the given command in the work directory. `xvfb-run -a` takes the
# display: Xvfb's own lock refuses a number another server holds and
# xvfb-run retries the next, so two runs never share one. The display it
# took is written to the root for the shots to name.
#
# The command starts once kitty answers on its own socket. A kitty still
# starting on a loaded runner answers none of view's startup questions
# inside the 400 ms view gives a terminal, and view then runs the whole
# session with no pictures.
start_kitty() {
    # read by the sh the wrapper below starts, which expands them itself
    # shellcheck disable=SC2016
    local ready='i=0
while [ "$i" -lt 100 ] && ! kitten @ --to "unix:$0" ls >/dev/null 2>&1; do
    sleep 0.1
    i=$((i + 1))
done
exec "$@"'
    (cd "$ROOT/work" && exec xvfb-run -a -f "$ROOT/xauth" \
        -s '-screen 0 1280x800x24' \
        sh -c 'printf "%s\n" "$DISPLAY" >"$0" && exec "$@"' "$ROOT/display" \
        env XDG_CONFIG_HOME="$ROOT/cfg" XDG_DATA_HOME="$ROOT/data" \
        XDG_STATE_HOME="$ROOT/state" XDG_CACHE_HOME="$ROOT/cache" \
        VIEW_LOG="$ROOT/view.log" \
        kitty --config NONE --dump-bytes "$ROOT/kitty.bytes" -o font_size=10 \
        -o allow_remote_control=yes --listen-on "unix:$ROOT/kitty.sock" \
        -o cursor_blink_interval=0 -o remember_window_size=no \
        -o initial_window_width=1270 -o initial_window_height=790 \
        -e sh -c "$ready" "$ROOT/kitty.sock" "$@" >"$ROOT/kitty.log" 2>&1) &
    XVFB_PID=$!
}

kitten_to() { kitten @ --to "unix:$ROOT/kitty.sock" "$@"; }
type_text() {
    kitten_to send-text -- "$1" || {
        fail "kitten could not type '$1' into kitty"
        return 1
    }
}

kitty_listening() { kitten_to ls >"$ROOT/ls.json" 2>/dev/null; }

# The first number after `"key": ` in kitty's window list.
ls_number() {
    local n
    n=$(sed -n "/\"$1\": *[0-9]/{s/.*\"$1\": *\\([0-9][0-9]*\\).*/\\1/p;q;}" "$ROOT/ls.json") &&
        [ -n "$n" ] || {
        fail "kitty's window list holds no number for $1"
        return 1
    }
    printf '%s\n' "$n"
}

# Whether `$1` is a whole number above zero.
is_count() { case "$1" in ('' | *[!0-9]* | 0*) return 1 ;; esac; }

comm_is_view() { [ "$(ps -o comm= -p "$1" 2>/dev/null | tr -d ' ')" = view ]; }

# The `view` kitty runs, or the one in the tmux pane kitty runs.
record_view() {
    local pid
    if [ -n "$TMUX_SOCKET" ]; then
        # the session holds one pane
        pid=$(tmux -S "$TMUX_SOCKET" list-panes -F '#{pane_pid}') || {
            fail "tmux list-panes could not name the pane's process"
            return 1
        }
    else
        pid=$(ls_number pid) || return 1
    fi
    # the wrapper start_kitty runs keeps this pid and becomes view
    wait_succeeds "the process kitty shows (pid $pid) to be view" \
        comm_is_view "$pid" || return 1
    VIEW_PIDS+=("$pid")
    VIEW_PID=$pid
}

# Every graphics command kitty was sent, one per line, without its payload.
graphics_commands() {
    LC_ALL=C grep -ao $'\x1b_G[^;\x1b]*' "$ROOT/kitty.bytes" 2>/dev/null | cut -c4- || true
}

# The value of `key` in one graphics command's control data.
control() { printf ',%s,\n' "$1" | sed -n "s/.*,$2=\\([^,]*\\),.*/\\1/p"; }

placements() { graphics_commands | grep -E '(^|,)a=p(,|$)' | grep -E '(^|,)U=1(,|$)' || true; }

placed_more_than() { [ "$(placements | wc -l)" -gt "$1" ]; }

# The cell size, the cell grid's pixel origin inside kitty's window, and
# the window's id, from kitty's own window list and its window's pixels.
WIN_ID="" CELL_W="" CELL_H="" ORIGIN_X="" ORIGIN_Y=""
measure_cells() {
    kitty_listening || {
        fail "kitty does not answer on its socket"
        return 1
    }
    local cols lines info width="" height=""
    DISPLAY_NAME=$(cat "$ROOT/display" 2>/dev/null) && [ -n "$DISPLAY_NAME" ] || {
        fail "xvfb-run wrote no display name"
        return 1
    }
    WIN_ID=$(ls_number platform_window_id) || return 1
    cols=$(ls_number columns) || return 1
    lines=$(ls_number lines) || return 1
    info=$(XAUTHORITY="$ROOT/xauth" xwininfo -display "$DISPLAY_NAME" -id "$WIN_ID") || {
        fail "xwininfo could not read window $WIN_ID on $DISPLAY_NAME"
        return 1
    }
    read -r width height <<<"$(printf '%s\n' "$info" |
        sed -n 's/.*-geometry \([0-9]*\)x\([0-9]*\).*/\1 \2/p')"
    is_count "$width" && is_count "$height" || {
        fail "xwininfo gave window $WIN_ID no geometry"
        return 1
    }
    is_count "$cols" && is_count "$lines" || {
        fail "kitty reports a grid of ${cols}x$lines cells"
        return 1
    }
    CELL_W=$((width / cols))
    CELL_H=$((height / lines))
    # kitty centres the grid in its window
    ORIGIN_X=$(((width - cols * CELL_W) / 2))
    ORIGIN_Y=$(((height - lines * CELL_H) / 2))
}

shoot() {
    XAUTHORITY="$ROOT/xauth" import -display "$DISPLAY_NAME" -window "$WIN_ID" "$ROOT/$1.png" || {
        fail "import could not shoot window $WIN_ID into $1.png"
        return 1
    }
}

# The mean colour of a 5x5 patch centred on pixel x,y of a shot, as r,g,b.
sample() {
    magick_cmd "$ROOT/$1.png" -crop "5x5+$(($2 - 2))+$(($3 - 2))" +repage -scale 1x1! \
        -format '%[fx:round(255*r)],%[fx:round(255*g)],%[fx:round(255*b)]' info:
}

within() {
    awk -v a="$1" -v b="$2" -v t="$3" 'BEGIN {
        split(a, x, ","); split(b, y, ",")
        for (i = 1; i <= 3; i++) { d = x[i] - y[i]; if (d < 0) d = -d; if (d > t) exit 1 }
    }'
}

# The four quadrant centres of a picture shown in the cells at col,row
# sized cols x rows, each within `tolerance` of its fixture colour. kitty
# fits a picture into its cells with its aspect kept and centres it, so the
# centres stand a quarter of the shorter side from the middle.
assert_quadrants() {
    local shot="$1" col="$2" row="$3" cols="$4" rows="$5" tolerance="$6"
    local left top width height cx cy q dx dy got want i=0
    left=$((ORIGIN_X + col * CELL_W))
    top=$((ORIGIN_Y + row * CELL_H))
    width=$((cols * CELL_W))
    height=$((rows * CELL_H))
    cx=$((left + width / 2))
    cy=$((top + height / 2))
    q=$(((width < height ? width : height) / 4))
    for want in $QUADRANTS; do
        case "$i" in
        (0) dx=-$q dy=-$q ;;
        (1) dx=$q dy=-$q ;;
        (2) dx=-$q dy=$q ;;
        (*) dx=$q dy=$q ;;
        esac
        got=$(sample "$shot" $((cx + dx)) $((cy + dy))) || {
            fail "ImageMagick could not read pixel $((cx + dx)),$((cy + dy)) of $shot.png"
            return 1
        }
        within "$got" "$want" "$tolerance" || {
            fail "quadrant $((i + 1)) at pixel $((cx + dx)),$((cy + dy)) of $shot.png is $got, wanted $want within $tolerance"
            return 1
        }
        i=$((i + 1))
    done
}

# The last picture placement kitty was sent, checked and left in PLACED as
# `id col row cols rows`: shown with Unicode placeholders and still held.
PLACED=""
last_placement() {
    local last id p cols rows
    last=$(placements | tail -1)
    [ -n "$last" ] || {
        fail "kitty was sent no placement with U=1"
        return 1
    }
    id=$(control "$last" i)
    p=$(control "$last" p)
    cols=$(control "$last" c)
    rows=$(control "$last" r)
    [ -n "$id" ] && [ -n "$p" ] && [ -n "$cols" ] && [ -n "$rows" ] || {
        fail "the placement '$last' does not name its picture, cells and placement id"
        return 1
    }
    # view repeats an identical placement, so the window opens at the last
    # line equal to it
    local after
    after=$(graphics_commands | LAST="$last" awk '
        $0 == ENVIRON["LAST"] { tail = ""; next }
        { tail = tail $0 "\n" }
        END { printf "%s", tail }')
    if matches "(^|,)a=d(,.*)?,i=$id(,|$)|(^|,)i=$id,(.*,)?a=d(,|$)" "$after"; then
        fail "picture $id was deleted after its last placement"
        return 1
    fi
    PLACED="$id $(((p - 1) & 4095)) $(((p - 1) >> 12)) $cols $rows"
}

# The columns of the picker frame's left border, its list/preview separator
# and its right border on screen row `row`, as `left separator right`. The
# frame is the nearest one above `row` whose top corners span column `col`,
# and kitty's own text of the screen is read, so no layout is computed here.
PANES=""
picker_panes() {
    local row="$1" col="$2"
    kitten_to get-text --extent screen >"$ROOT/screen.txt" || {
        fail "kitten could not read the screen's text"
        return 1
    }
    PANES=$(perl -CSD -e '
        my ($row, $col, $file) = @ARGV;
        open my $f, "<", $file or exit 2;
        # a placeholder cell carries its row and column as combining marks
        my @l = map { my $x = $_; $x =~ s/\p{Mn}//g; $x } <$f>;
        exit 3 if $row > $#l;
        for (my $r = $row - 1; $r >= 0; $r--) {
            my $left = rindex(substr($l[$r], 0, $col), "\x{256D}");
            my $right = index($l[$r], "\x{256E}", $col);
            next if $left < 0 || $right < 0;
            for my $i ($left + 1 .. $right - 1) {
                if (substr($l[$row], $i, 1) eq "\x{2502}") {
                    print "$left $i $right\n";
                    exit 0;
                }
            }
            exit 4;
        }
        exit 5;' "$row" "$col" "$ROOT/screen.txt") || {
        fail "screen row $row holds no picker frame with a separator around column $col (perl exit $?)"
        return 1
    }
}

# A picture on kitty is drawn sharp, from the command line and in the
# picker's preview, both in one kitty.
leg_kitty() {
    CURRENT_LEG=kitty
    needs xvfb-run kitty kitten xwininfo import magick perl pgrep || return 0
    new_root || return 1
    start_kitty "$VIEW_BIN" quadrants.png
    wait_succeeds "kitty's remote control" kitty_listening || return 1
    record_view || return 1
    wait_succeeds "a placement of the picture" placed_more_than 0 || return 1
    sleep "$SETTLE_SECS"
    measure_cells || return 1
    shoot viewer || return 1
    last_placement || return 1
    local id col row cols rows
    read -r id col row cols rows <<<"$PLACED"
    assert_quadrants viewer "$col" "$row" "$cols" "$rows" "$SHARP_TOLERANCE" || return 1
    pass "view quadrants.png on kitty places picture $id with U=1 over ${cols}x$rows cells, and its four quadrants read within $SHARP_TOLERANCE"

    CURRENT_LEG=kitty_picker
    local before viewer_id=$id
    before=$(placements | wc -l)
    type_text q || return 1
    type_text ':View picker files'$'\r' || return 1
    type_text quadrants || return 1
    wait_succeeds "a placement in the picker's preview" placed_more_than "$before" || return 1
    sleep "$SETTLE_SECS"
    shoot picker || return 1
    last_placement || return 1
    read -r id col row cols rows <<<"$PLACED"
    [ "$id" != "$viewer_id" ] || {
        fail "the preview placed the viewer's picture $id again"
        return 1
    }
    picker_panes "$row" "$col" || return 1
    local left sep right
    read -r left sep right <<<"$PANES"
    [ "$col" -gt "$sep" ] && [ "$((col + cols))" -le "$right" ] || {
        fail "the preview's picture covers columns $col to $((col + cols - 1)), outside the preview pane between the separator on column $sep and the right border on column $right"
        return 1
    }
    assert_quadrants picker "$col" "$row" "$cols" "$rows" "$SHARP_TOLERANCE" || return 1
    pass "the picker's preview of quadrants.png places picture $id with U=1 over ${cols}x$rows cells from column $col, inside the preview pane between the separator on column $sep and the border on column $right, and its four quadrants read within $SHARP_TOLERANCE"
    type_text $'\x1b' || return 1
    type_text ':qa!'$'\r' || return 1
    wait_succeeds "view to exit" gone "$VIEW_PID" || return 1
    stop_kitty
}

# The cells holding a half-block in the tmux pane, as `col row cols rows`.
# Quiet, since the wait polls it: 2 when tmux cannot capture the pane, 3
# when perl cannot read it.
half_block_cells() {
    local pane
    pane=$(tmux -S "$TMUX_SOCKET" capture-pane -p) || return 2
    perl -CS -ne 'if (/\x{2580}/) { $f = index($_, "\x{2580}"); $l = rindex($_, "\x{2580}");
            $t = $. - 1 unless defined $t; $b = $. - 1;
            $L = $f if !defined $L || $f < $L; $R = $l if !defined $R || $l > $R }
            END { print "$L $t ", $R - $L + 1, " ", $b - $t + 1, "\n" if defined $t }' \
        <<<"$pane" || return 3
}

shows_half_blocks() { [ -n "$(half_block_cells)" ]; }

# Behind tmux kitty is sent no graphics command at all, and the picture is
# drawn in half-blocks.
leg_tmux() {
    CURRENT_LEG=tmux
    needs xvfb-run kitty kitten xwininfo import magick perl pgrep tmux || return 0
    new_root || return 1
    TMUX_SOCKET=$ROOT/tmux.sock
    printf 'set -g status off\nset -g default-terminal tmux-256color\n' >"$ROOT/tmux.conf"
    start_kitty tmux -S "$TMUX_SOCKET" -f "$ROOT/tmux.conf" new-session \
        env TERM=tmux-256color "$VIEW_BIN" quadrants.png
    wait_succeeds "kitty's remote control" kitty_listening || return 1
    wait_succeeds "the half-block picture" shows_half_blocks || return 1
    record_view || return 1
    sleep "$SETTLE_SECS"
    measure_cells || return 1
    shoot viewer || return 1
    local commands col row cols rows
    commands=$(graphics_commands | wc -l)
    [ "$commands" -eq 0 ] || {
        fail "kitty was sent $commands graphics commands through tmux, first: $(graphics_commands | head -1)"
        return 1
    }
    local cells code=0
    cells=$(half_block_cells) || code=$?
    case "$code" in
    (0) ;;
    (2)
        fail "tmux capture-pane could not read the pane"
        return 1
        ;;
    (*)
        fail "perl could not read the pane's half-blocks (exit $code)"
        return 1
        ;;
    esac
    [ -n "$cells" ] || {
        fail "the pane holds no half-block at the shot"
        return 1
    }
    read -r col row cols rows <<<"$cells"
    assert_quadrants viewer "$col" "$row" "$cols" "$rows" "$HALF_BLOCK_TOLERANCE" || return 1
    pass "view quadrants.png in tmux on kitty sends kitty no graphics command and draws ${cols}x$rows half-block cells whose quadrants read within $HALF_BLOCK_TOLERANCE"
    tmux -S "$TMUX_SOCKET" kill-server 2>/dev/null || true
    TMUX_SOCKET=""
    wait_succeeds "view to exit" gone "$VIEW_PID" || return 1
    stop_kitty
}

# Under the user's own config in tmux alone the picture is half-blocks in
# each quadrant colour, as foreground and as background.
leg_half_block() {
    CURRENT_LEG=half_block
    needs tmux || return 0
    if [ ! -d "$HOME/.config/nvim" ]; then
        skip "no ~/.config/nvim on this host, and this leg runs the picture under a real config"
        return 0
    fi
    new_root || return 1
    local out="$ROOT/half.ansi" rgb blocks
    VIEW_BIN="$VIEW_BIN" sh "$CAP_SH" --ansi --size 80x24 "$out" -- "$ROOT/work/quadrants.png" \
        2>"$ROOT/cap.log" || {
        fail "cap.sh failed: $(tail -1 "$ROOT/cap.log")"
        return 1
    }
    blocks=$({ grep -o '▀' "$out" || true; } | wc -l | tr -d ' ')
    [ "$blocks" -gt 0 ] || {
        fail "the capture holds no half-block"
        return 1
    }
    for rgb in $QUADRANTS; do
        rgb=$(printf '%s' "$rgb" | tr , ';')
        grep -q "38;2;${rgb}[m;]" "$out" && grep -q "48;2;${rgb}[m;]" "$out" || {
            fail "the capture has no 38;2;$rgb foreground and 48;2;$rgb background"
            return 1
        }
    done
    pass "view quadrants.png at 80x24 under the real config draws $blocks half-blocks with each quadrant colour as foreground and background"
}

# nothing here is read out of the source
preflight_done
if [ "$(uname -s)" != Linux ]; then
    CURRENT_LEG=image
    skip "Linux only, host is $(uname -s)"
    exit 0
fi
[ -f "$FIXTURE" ] || {
    printf 'FAIL: the fixture is missing at %s\n' "$FIXTURE" >&2
    exit 1
}
ensure_artifact "$VIEW_BIN" "$TARGET_ROOT/release/view" \
    cargo build --release -p view || exit 1

# `bash scripts/acceptance/image.sh tmux` runs that leg alone.
LEGS="kitty tmux half_block"
if [ "$#" -eq 0 ]; then
    read -r -a PICKED <<<"$LEGS"
else
    PICKED=("$@")
fi
for leg in "${PICKED[@]}"; do
    case " $LEGS " in
    (*" $leg "*) "leg_$leg" ;;
    (*)
        printf 'FAIL: no leg named %s; the legs are: %s\n' "$leg" "$LEGS" >&2
        exit 1
        ;;
    esac
done
