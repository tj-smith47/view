#!/usr/bin/env bash
#
# Media handoff acceptance: a video opened from the command line, the file
# tree and the picker hands the terminal to the player, and the editor comes
# back when the player exits, however it exits.
#
# The player is the committed stand-in (`scripts/test-fixtures/fake-mpv`)
# behind a wrapper this script writes. The wrapper numbers each start and
# keeps the stand-in's pid, so the order of two plays is read from files and
# never from timing.
#
# The notices this asserts are read out of the source that words them, and
# the stand-in's banner out of the stand-in.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd -- "$SCRIPT_DIR/../.." && pwd)
# shellcheck source=scripts/acceptance/artifacts.sh
. "$SCRIPT_DIR/artifacts.sh"
VIEW_BIN=${VIEW_BIN:-$TARGET_ROOT/release/view}
FAKE_MPV=$REPO_ROOT/scripts/test-fixtures/fake-mpv
OPEN_RS=$REPO_ROOT/crates/view-core/src/update/open.rs
NATIVE_OPEN_RS=$REPO_ROOT/crates/view-core/src/native/open.rs
MEDIA_RS=$REPO_ROOT/crates/view/src/media.rs
# The scratch buffer's text, which no tree or picker row lists, so it reads
# as the editor frame and nothing drawn over it.
EDITOR_TEXT='the editor frame'

COLS=120
ROWS=30
POLL=0.2
# Every wait here is for a screen a person is looking at, so a generous
# bound only lengthens a failing run.
WAIT_SECS=20

SESSION=""
ROOT=""
CURRENT_LEG=startup
DUMP_DIR=$(dump_dir view-media)

cleanup() {
    local code=$?
    reap_views || code=1
    if [ -n "$SESSION" ]; then
        tmux kill-session -t "$SESSION" 2>/dev/null || true
    fi
    if [ -n "$ROOT" ]; then
        reap_players || code=1
        rm -rf "$ROOT"
    fi
    if [ "$code" -eq 0 ] || [ -z "$(ls -A "$DUMP_DIR" 2>/dev/null)" ]; then
        rm -rf "$DUMP_DIR"
    else
        printf '      pane dumps kept in %s\n' "$DUMP_DIR" >&2
    fi
    exit "$code"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

fail() {
    local dump="$DUMP_DIR/$CURRENT_LEG.pane"
    pane >"$dump" 2>/dev/null || true
    printf 'FAIL [%s]: %s\n' "$CURRENT_LEG" "$1" >&2
    printf '      pane dump: %s\n' "$dump" >&2
    # the root goes on the way out, and the log and the player records are
    # what says why a leg saw no player or no notice
    if [ -n "$ROOT" ]; then
        cp "$ROOT/view.log" "$DUMP_DIR/$CURRENT_LEG.log" 2>/dev/null || true
        cp -R "$ROOT/rec" "$DUMP_DIR/$CURRENT_LEG.rec" 2>/dev/null || true
        printf '      view log and player records: %s.{log,rec}\n' \
            "$DUMP_DIR/$CURRENT_LEG" >&2
    fi
    return 1
}

# A stand-in this run started and nothing stopped is an orphan, which is
# the defect the signal leg is about, so it fails the run wherever it is
# found. A recorded pid whose process is no longer the stand-in was reused
# after the player exited, and is left alone.
reap_players() {
    local f pid alive=""
    for f in "$ROOT"/rec/pid.*; do
        [ -f "$f" ] || continue
        pid=$(cat "$f")
        if holds "$FAKE_MPV" "$(ps -p "$pid" -o args= 2>/dev/null || true)"; then
            alive="$alive $pid"
            kill -9 "$pid" 2>/dev/null || true
        fi
    done
    if [ -n "$alive" ]; then
        printf 'FAIL: a player outlived the run (pid%s)\n' "$alive" >&2
        return 1
    fi
}

# The whole string literal a `format!` call in a source file opens with that
# holds a notice's needle. The call wraps its literal onto the next line once
# it outgrows one, so both lines are read, and comments and the test module
# are skipped so a doc line or a test literal holding the needle is not read.
notice_text() {
    local file="$1" needle="$2" text
    text=$(awk '
        /^#\[cfg\(test\)\]/ { exit }
        /^[[:space:]]*\/\// { next }
        opened { print; opened = 0; next }
        /format!\($/ { opened = 1; next }
        /format!\("/ { sub(/.*format!\(/, ""); print }
    ' "$file" | grep -oE "^[[:space:]]*\"[^\"]*${needle}[^\"]*\"" | head -1 |
        sed -E 's/^[[:space:]]*"//; s/"$//') || true
    if [ -z "$text" ]; then
        printf 'FAIL: no notice holding "%s" in %s any more\n' "$needle" "$file" >&2
        return 1
    fi
    printf '%s' "$text"
}

# A fresh root: a config of view's own whose player is the numbering
# wrapper, the files the legs open, and an empty record directory.
new_root() {
    if [ -n "$ROOT" ]; then
        reap_players || return 1
        rm -rf "$ROOT"
    fi
    ROOT=$(mktemp -d "$(scratch_root)/view-media-XXXXXX")
    mkdir -p "$ROOT/cfg/view" "$ROOT/cfg/nvim" "$ROOT/data" "$ROOT/state" \
        "$ROOT/cache" "$ROOT/rec" "$ROOT/work"
    : >"$ROOT/cfg/nvim/init.lua"
    printf '[media]\nplayer = "%s"\n' "$ROOT/player" >"$ROOT/cfg/view/view.toml"
    cat >"$ROOT/player" <<PLAYER
#!/usr/bin/env bash
set -eu
rec='$ROOT/rec'
n=\$(cat "\$rec/count" 2>/dev/null || echo 0)
n=\$((n + 1))
echo "\$n" >"\$rec/count"
echo "\$\$" >"\$rec/pid.\$n"
FAKE_MPV_ARGV="\$rec/argv.\$n" exec '$FAKE_MPV' "\$@"
PLAYER
    chmod +x "$ROOT/player"
    # the stand-in reads no container, so the bytes only have to exist
    printf 'not a video\n' >"$ROOT/work/a.mp4"
    printf 'not a video\n' >"$ROOT/work/b.mkv"
    printf '%s\n' "$EDITOR_TEXT" >"$ROOT/work/notes.txt"
}

# view in a tmux session of its own, run from the work directory with the
# given arguments, and the `PLAYER_ENV` assignments in its environment.
PLAYER_ENV=()
start_view() {
    local tag="$1"
    shift
    SESSION="view-media-$$-$tag"
    tmux kill-session -t "$SESSION" 2>/dev/null || true
    tmux new-session -d -s "$SESSION" -x "$COLS" -y "$ROWS" -c "$ROOT/work" \
        env XDG_CONFIG_HOME="$ROOT/cfg" XDG_DATA_HOME="$ROOT/data" \
        XDG_STATE_HOME="$ROOT/state" XDG_CACHE_HOME="$ROOT/cache" \
        VIEW_LOG="$ROOT/view.log" TERM=xterm-256color ${PLAYER_ENV[@]+"${PLAYER_ENV[@]}"} "$VIEW_BIN" "$@"
}

# The player's screen gone and the scratch buffer's text drawn in its place.
editor_shown() {
    local now_on
    now_on=$(pane)
    holds "$EDITOR_TEXT" "$now_on" || return 1
    ! holds "$BANNER" "$now_on"
}

wait_editor() {
    wait_succeeds "$1" editor_shown
}

# The tree's selection marker on the row the pattern names. It moves only
# on a key the tree itself took.
tree_selects() {
    matches "> +[^ ]+ $1 " "$(pane)"
}

wait_playing() {
    wait_on_pane "$BANNER" "$WAIT_SECS" "$1" >/dev/null
}

# The path arguments a numbered start received after its `--`, one per
# line.
paths_of() {
    local record="$ROOT/rec/argv.$1" arg seen=0
    [ -f "$record" ] || return 1
    while IFS= read -r -d '' arg; do
        if [ "$seen" -eq 1 ]; then
            printf '%s\n' "${arg##*/}"
        elif [ "$arg" = -- ]; then
            seen=1
        fi
    done <"$record"
}

starts() { cat "$ROOT/rec/count" 2>/dev/null || echo 0; }

started() { [ "$(starts)" -ge "$1" ]; }

wait_starts() {
    wait_succeeds "$2: $1 player starts" started "$1"
}

wait_pid_gone() {
    wait_succeeds "$2 (pid $1) still runs" gone "$1"
}

# The session ended and its view gone: a view still exiting writes its
# theme cache into a root the next leg has already removed.
close_leg() {
    end_session
    wait_pid_gone "$VIEW_PID" "view after its session ended"
}

leg_command_line() {
    CURRENT_LEG=command_line
    new_root
    start_view cli notes.txt a.mp4 b.mkv
    wait_playing "the player the command line started" || return 1
    watch_view "$SESSION" || return 1
    local got
    got=$(paths_of 1 | tr '\n' ' ')
    [ "$got" = "a.mp4 b.mkv " ] || {
        fail "one start should hold both paths after --, in order; it held: $got"
        return 1
    }
    send_text q
    wait_editor "the editor after the player exits" || return 1
    [ "$(starts)" -eq 1 ] || {
        fail "two paths on the command line started the player $(starts) times"
        return 1
    }
    pass 'view a.mp4 b.mkv starts the player once with both paths after --, and the editor comes back'
    close_leg
}

leg_tree() {
    CURRENT_LEG=tree
    new_root
    rm "$ROOT/work/b.mkv"
    start_view tree notes.txt
    wait_editor "the editor" || return 1
    watch_view "$SESSION" || return 1
    send_text ':View tree'
    send_key Enter
    wait_on_pane a.mp4 "$WAIT_SECS" "the file tree" >/dev/null || return 1
    # the tree lists a.mp4 above notes.txt. Down then Up leaves the
    # selection on a.mp4 only when the tree has the keys, whichever row it
    # started on
    send_key Down
    wait_succeeds "the tree selecting notes.txt" tree_selects 'notes\.txt' || return 1
    send_key Up
    wait_succeeds "the tree selecting a.mp4" tree_selects 'a\.mp4' || return 1
    send_key Enter
    wait_playing "the player the tree started" || return 1
    [ "$(paths_of 1)" = a.mp4 ] || {
        fail "the tree started the player with: $(paths_of 1 | tr '\n' ' ')"
        return 1
    }
    send_text q
    wait_editor "the editor after the player exits" || return 1
    pass '<CR> on a video in the tree plays it, and the editor comes back'
    close_leg
}

# Opens the picker, types `query` and presses <CR> once `other`, the
# video the query leaves out, has left the list.
pick() {
    local query="$1" other="$2"
    send_text ':View picker'
    send_key Enter
    wait_on_pane "$other" "$WAIT_SECS" "the picker" >/dev/null || return 1
    send_text "$query"
    wait_gone "$other" "$WAIT_SECS" "the filtered picker" >/dev/null || return 1
    send_key Enter
}

leg_picker() {
    CURRENT_LEG=picker
    new_root
    start_view picker notes.txt
    wait_editor "the editor" || return 1
    watch_view "$SESSION" || return 1
    pick a.mp4 b.mkv || return 1
    wait_playing "the player the picker started" || return 1
    [ "$(paths_of 1)" = a.mp4 ] || {
        fail "the picker started the player with: $(paths_of 1 | tr '\n' ' ')"
        return 1
    }
    send_text q
    wait_editor "the editor after the player exits" || return 1
    pass '<CR> on a video in the picker plays it, and the editor comes back'
    close_leg
}

leg_missing_player() {
    CURRENT_LEG=missing_player
    new_root
    # relative, so the notice fits on one row of its toast
    printf '[media]\nplayer = "./no-such-player"\n' >"$ROOT/cfg/view/view.toml"
    start_view missing notes.txt
    wait_editor "the editor" || return 1
    watch_view "$SESSION" || return 1
    pick a.mp4 b.mkv || return 1
    wait_on_pane "$MISSING_NOTICE" "$WAIT_SECS" "the missing-player notice" >/dev/null || return 1
    pass "a player path that does not exist says '$MISSING_NOTICE'"
    close_leg
}

leg_interrupt() {
    CURRENT_LEG=interrupt
    new_root
    start_view interrupt notes.txt
    wait_editor "the editor" || return 1
    watch_view "$SESSION" || return 1
    pick a.mp4 b.mkv || return 1
    wait_playing "the player" || return 1
    local player
    player=$(cat "$ROOT/rec/pid.1")
    send_key C-c
    wait_pid_gone "$player" "the player after <C-c>" || return 1
    wait_editor "the editor after <C-c>" || return 1
    kill -0 "$VIEW_PID" 2>/dev/null || {
        fail "<C-c> during playback ended view"
        return 1
    }
    pass '<C-c> during playback ends the player, and view stays with its frame back'
    close_leg
}

leg_exit_code() {
    CURRENT_LEG=exit_code
    new_root
    PLAYER_ENV=(FAKE_MPV_EXIT=2)
    start_view exit notes.txt
    wait_editor "the editor" || return 1
    watch_view "$SESSION" || return 1
    pick a.mp4 b.mkv || return 1
    wait_playing "the player" || return 1
    send_text q
    wait_on_pane "$EXIT_NOTICE" "$WAIT_SECS" "the exit-code notice" >/dev/null || return 1
    PLAYER_ENV=()
    pass "a player exiting 2 says '$EXIT_NOTICE'"
    close_leg
}

# Keys typed while the first video plays: the first goes to the player and
# ends it, and view reads the rest once it has the terminal back, so they
# pick the second video after the first has exited.
leg_back_to_back() {
    CURRENT_LEG=back_to_back
    new_root
    start_view back notes.txt
    wait_editor "the editor" || return 1
    watch_view "$SESSION" || return 1
    pick a.mp4 b.mkv || return 1
    wait_playing "the first player" || return 1
    send_text 'q:View picker'
    send_key Enter
    send_text b.mkv
    # the picker has to settle on the filtered list before <CR>
    wait_on_pane b.mkv "$WAIT_SECS" "the second picker" >/dev/null || return 1
    wait_gone a.mp4 "$WAIT_SECS" "the filtered picker" >/dev/null || return 1
    send_key Enter
    wait_starts 2 "the second start" || return 1
    wait_succeeds "the second start's arguments" test -s "$ROOT/rec/argv.2" || return 1
    local first second
    first=$(paths_of 1 | tr '\n' ' ')
    second=$(paths_of 2 | tr '\n' ' ')
    [ "$first" = "a.mp4 " ] && [ "$second" = "b.mkv " ] || {
        fail "the two starts held '$first' then '$second'"
        return 1
    }
    send_text q
    wait_editor "the editor after the second player" || return 1
    pass 'two videos picked back to back play in order: a.mp4, then b.mkv'
    close_leg
}

leg_engine_edit() {
    CURRENT_LEG=engine_edit
    new_root
    start_view engine notes.txt
    wait_editor "the editor" || return 1
    watch_view "$SESSION" || return 1
    send_text ':e a.mp4'
    send_key Enter
    wait_playing "the player :e started" || return 1
    [ "$(paths_of 1)" = a.mp4 ] || {
        fail ":e a.mp4 started the player with: $(paths_of 1 | tr '\n' ' ')"
        return 1
    }
    send_text q
    wait_editor "the editor after the player exits" || return 1
    pass ':e a.mp4 plays it, and the editor comes back on notes.txt'
    close_leg
}

# nvim edits two videos from a timer while the first plays and the keys
# are lent. Both opens wait for the first run to end and play as one run.
leg_mid_playback() {
    CURRENT_LEG=mid_playback
    new_root
    printf 'not a video\n' >"$ROOT/work/c.webm"
    cat >"$ROOT/cfg/nvim/init.lua" <<LUA
local rec = '$ROOT/rec'
local timer = vim.uv.new_timer()
timer:start(100, 100, vim.schedule_wrap(function()
  if vim.uv.fs_stat(rec .. '/count') then
    timer:stop()
    vim.cmd.edit('b.mkv')
    vim.cmd.edit('c.webm')
    vim.fn.writefile({}, rec .. '/edited')
  end
end))
LUA
    start_view mid notes.txt
    wait_editor "the editor" || return 1
    watch_view "$SESSION" || return 1
    send_text ':e a.mp4'
    send_key Enter
    wait_playing "the first player" || return 1
    wait_succeeds "nvim's edits during playback" test -e "$ROOT/rec/edited" || return 1
    send_text q
    wait_starts 2 "the run after the first" || return 1
    wait_succeeds "the second run's arguments" test -s "$ROOT/rec/argv.2" || return 1
    local first second
    first=$(paths_of 1 | tr '\n' ' ')
    second=$(paths_of 2 | tr '\n' ' ')
    [ "$first" = "a.mp4 " ] && [ "$second" = "b.mkv c.webm " ] || {
        fail "the two starts held '$first' then '$second'"
        return 1
    }
    send_text q
    wait_editor "the editor after the second player" || return 1
    [ "$(starts)" -eq 2 ] || {
        fail "the edits during playback started the player $(starts) times"
        return 1
    }
    pass ':e b.mkv and :e c.webm during playback play as one run after a.mp4'
    close_leg
}

leg_hangup() {
    CURRENT_LEG=hangup
    new_root
    start_view hangup notes.txt a.mp4
    wait_playing "the player" || return 1
    watch_view "$SESSION" || return 1
    local player
    player=$(cat "$ROOT/rec/pid.1")
    kill -HUP "$VIEW_PID"
    wait_pid_gone "$player" "the player after SIGHUP to view" || return 1
    wait_pid_gone "$VIEW_PID" "view after SIGHUP" || return 1
    grep -Fq "$STOP_LOG" "$ROOT/view.log" || {
        fail "view's log does not say '$STOP_LOG' after SIGHUP"
        return 1
    }
    pass "SIGHUP to view during playback ends view, which logs '$STOP_LOG', and leaves no player"
    close_leg
}

for tool in tmux awk sed grep pgrep; do
    preflight_only || command -v "$tool" >/dev/null 2>&1 || {
        printf 'FAIL: %s is not on PATH; this acceptance drives a real terminal\n' "$tool" >&2
        exit 1
    }
done
[ -x "$FAKE_MPV" ] || {
    printf 'FAIL: the stand-in player is missing at %s\n' "$FAKE_MPV" >&2
    exit 1
}
ensure_artifact "$VIEW_BIN" "$TARGET_ROOT/release/view" \
    cargo build --release -p view || exit 1

BANNER=$(sed -n "s/^printf '\\([^'\\\\]*\\).*/\\1/p" "$FAKE_MPV" | head -1)
[ -n "$BANNER" ] || {
    printf 'FAIL: no banner printf in %s any more\n' "$FAKE_MPV" >&2
    exit 1
}
# Two or three words of each notice, so a toast that wraps its line still
# shows the needle on one row.
MISSING_NOTICE=$(notice_text "$NATIVE_OPEN_RS" '\{\} was not found\. Set') || exit 1
read -r first second third _ <<<"${MISSING_NOTICE#*\{\} }"
MISSING_NOTICE="$first $second $third"
EXIT_NOTICE=$(notice_text "$OPEN_RS" 'exited with code') || exit 1
EXIT_NOTICE=${EXIT_NOTICE%\{code\}*}
EXIT_NOTICE="${EXIT_NOTICE##* exited }2"
STOP_LOG=$(sed -n 's/.*vlog::log("loan", "\(stopping the player\)").*/\1/p' "$MEDIA_RS" | head -1)
[ -n "$STOP_LOG" ] || {
    printf 'FAIL: no stopping-the-player log line in %s any more\n' "$MEDIA_RS" >&2
    exit 1
}

preflight_done

# `bash scripts/acceptance/media.sh tree picker` runs those legs alone.
LEGS="command_line tree picker missing_player interrupt exit_code back_to_back engine_edit mid_playback hangup"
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
