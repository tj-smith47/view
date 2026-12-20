#!/usr/bin/env bash
#
# Supervision conformance: every detection path driven through a real
# terminal session and observed where a user observes it, on the screen.
#
# The headless suite already proves the fold and the live suite already
# proves the wire facts against the pinned engine. Neither can reach the
# whole chain at once -- a key typed at a pty, view's own loop, a notice
# painted into a frame -- and a detection that never reaches the screen is
# indistinguishable from no detection at all for the person waiting at the
# editor. tmux is the instrument because it is the real terminal this tree
# already drives elsewhere.
#
# Every bound and every string this asserts is read out of the source that
# owns it, so a reworded notice or a retuned threshold fails here loudly
# instead of leaving the script asserting a claim the code stopped making.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd -- "$SCRIPT_DIR/../.." && pwd)
# shellcheck source=scripts/acceptance/artifacts.sh
. "$SCRIPT_DIR/artifacts.sh"
VIEW_BIN=${VIEW_BIN:-$TARGET_ROOT/release/view}
STUB_BIN=${STUB_BIN:-$TARGET_ROOT/release/view-ai-stub-agent}
FIXTURE=$REPO_ROOT/compat/fixtures/minimal
SUPERVISION_RS=$REPO_ROOT/crates/view-core/src/native/supervision.rs
HEARTBEAT_RS=$REPO_ROOT/crates/view-engine/src/heartbeat.rs
STALL_RS=$REPO_ROOT/crates/view-engine/src/stall.rs
AI_UPDATE_RS=$REPO_ROOT/crates/view-core/src/update/ai.rs

# What the exit legs' buffer holds, and what their shell prints once it has
# the tty back. Distinct strings, because the assertion that view left is
# exactly "the second one is on screen and the first one's frame is not".
EXIT_SEED='exit-path seed line'
SHELL_BACK='SHELL-HAS-THE-TTY'

# The pane the legs read. Wide enough that no notice or modal row is
# truncated before the text an assertion greps for, tall enough that the
# banner and the modal are on screen together.
COLS=120
ROWS=40
# How often the screen is read. Charged in full to every measurement below,
# so it is small next to the tightest window any of them assert (2.5s).
POLL=0.25

# One bracketed paste, sized past what a pipe will hold. This is the whole
# write-side induction: view sends a bracketed paste as a single
# `nvim_paste` message, so a peer that has stopped reading leaves exactly
# one message handed off and undelivered, which is what the write watch
# reports on. A flood of individual keys would fill the same pipe but only
# by giving the loop a large key backlog to work through first, which is a
# throughput question and not this one.
PASTE_BYTES=131072

SESSIONS=()
ROOTS=()
NVIM_PIDS=()
SESSION=""
ROOT=""
VIEW_PID=""
NVIM_PID=""
CURRENT_LEG=startup
DUMP_DIR=$(dump_dir view-acceptance)

cleanup() {
    local code=$?
    local pid session root
    reap_views || code=1
    # a detachable session's server outlives view by design, and a detach
    # taken for a death respawns one the leg never read a pid for
    if [ -s "${DETACH_PID_FILE:-}" ]; then
        NVIM_PIDS+=("$(cat "$DETACH_PID_FILE")")
    fi
    for pid in ${NVIM_PIDS[@]+"${NVIM_PIDS[@]}"}; do
        # continued before it is killed: the write-side leg leaves its
        # engine stopped, and a stopped process reaped by nothing outlives
        # the run holding a full pipe and its own address space
        kill -CONT "$pid" 2>/dev/null || true
        kill -9 "$pid" 2>/dev/null || true
    done
    for session in ${SESSIONS[@]+"${SESSIONS[@]}"}; do
        tmux kill-session -t "$session" 2>/dev/null || true
    done
    for root in ${ROOTS[@]+"${ROOTS[@]}"}; do
        [ -n "$root" ] && rm -rf "$root"
    done
    # kept only when there is something in them: a run that refused before it
    # ever opened a session has no pane to dump, and pointing at an empty
    # directory reads as evidence that does not exist
    if [ "$code" -eq 0 ] || [ -z "$(ls -A "$DUMP_DIR" 2>/dev/null)" ]; then
        rm -rf "$DUMP_DIR"
    else
        printf '      pane dumps kept in %s\n' "$DUMP_DIR" >&2
    fi
    exit "$code"
}
# The signals are named one at a time rather than shared with the EXIT trap,
# and each names the status a shell killed by it reports (128 + signal).
# `trap cleanup EXIT INT TERM` reads as though it covered them, and it does
# run the cleanup -- but the handler enters with `$?` from whatever the leg
# was doing, so the `exit "$code"` at its end reported 0 and an interrupted
# run read as a passing one in the log. HUP was not on the list at all,
# which is the signal an ssh session dropping under a running leg delivers.
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

fail() {
    local dump="$DUMP_DIR/$CURRENT_LEG.pane"
    pane >"$dump" 2>/dev/null || true
    printf 'FAIL [%s]: %s\n' "$CURRENT_LEG" "$1" >&2
    printf '      pane dump: %s\n' "$dump" >&2
    # the screen says what the user saw; the session's own log says why, and
    # the leg's root is removed on the way out, so it is copied out here or
    # it is gone
    if [ -n "${ROOT:-}" ] && [ -f "$ROOT/view.log" ]; then
        cp "$ROOT/view.log" "$DUMP_DIR/$CURRENT_LEG.log" 2>/dev/null || true
        printf '      view log:  %s\n' "$DUMP_DIR/$CURRENT_LEG.log" >&2
    fi
    # the byte stream the exit legs assert on, which the leg's root takes
    # with it on the way out: without it a reader of a failed restore-burst
    # match has the verdict and none of the bytes that produced it
    if [ -n "${ROOT:-}" ] && [ -f "$ROOT/pane.raw" ]; then
        cp "$ROOT/pane.raw" "$DUMP_DIR/$CURRENT_LEG.raw" 2>/dev/null || true
        printf '      pane bytes: %s\n' "$DUMP_DIR/$CURRENT_LEG.raw" >&2
    fi
    return 1
}

assert_within() {
    local measured="$1" lo="$2" hi="$3" what="$4"
    if ! in_range "$measured" "$lo" "$hi"; then
        fail "$what took ${measured}s, outside the [${lo}s, ${hi}s] the source's own thresholds bound it to"
        return 1
    fi
}

# A session of view's own, isolated from whatever this machine's user has
# configured: a personal init.lua floats errors of its own onto the screen
# and a personal view.toml can switch off the very affordance under test.
start_session() {
    local tag="$1" seed="$2"
    SESSION="view-acc-$$-$tag"
    ROOT=$(mktemp -d "${TMPDIR:-/tmp}/view-acc-$tag-XXXXXX")
    ROOTS+=("$ROOT")
    cp -R "$FIXTURE" "$ROOT/xdg_config_home"
    mkdir -p "$ROOT/xdg_data_home" "$ROOT/xdg_state_home" "$ROOT/xdg_cache_home"
    # the shipped default recovers a dead engine without asking, which is
    # the right default and the wrong one for an acceptance run that has to
    # observe the modal a user is offered
    printf '\n[supervision]\nauto_restart = false\n' >>"$ROOT/xdg_config_home/view/view.toml"
    printf '%s\n' "$seed" >"$ROOT/scratch.txt"

    tmux kill-session -t "$SESSION" 2>/dev/null || true
    SESSIONS+=("$SESSION")
    tmux new-session -d -s "$SESSION" -x "$COLS" -y "$ROWS" \
        "env VIEW_COMPAT_SOCK=$ROOT/compat.sock \
             XDG_CONFIG_HOME=$ROOT/xdg_config_home \
             XDG_DATA_HOME=$ROOT/xdg_data_home \
             XDG_STATE_HOME=$ROOT/xdg_state_home \
             XDG_CACHE_HOME=$ROOT/xdg_cache_home \
             VIEW_LOG=$ROOT/view.log \
             TERM=xterm-256color COLORTERM=truecolor \
             $VIEW_BIN $ROOT/scratch.txt"

    wait_on_pane "$seed" 30 "the seeded buffer" >/dev/null || return 1
    watch_view "$SESSION" || return 1
    read_engine_pid || return 1
}

# The engine behind the current session. Re-read after every restart: the
# recovery under test replaces the process, and a cleanup holding only the
# pid it started with would leave the replacement running.
read_engine_pid() {
    local start el
    start=$(now)
    while :; do
        NVIM_PID=$(pgrep -P "$VIEW_PID" -x nvim | head -1 || true)
        if [ -n "$NVIM_PID" ]; then
            NVIM_PIDS+=("$NVIM_PID")
            return 0
        fi
        el=$(elapsed "$start" "$(now)")
        if ! in_range "$el" 0 15; then
            fail "view (pid $VIEW_PID) has no nvim child after ${el}s"
            return 1
        fi
        sleep "$POLL"
    done
}

type_line() {
    tmux send-keys -t "$SESSION" -l "$1"
    tmux send-keys -t "$SESSION" Enter
}

# Text typed into the buffer and never written to the file, so a later
# reading of it off the screen can only have come back through nvim's own
# swap file.
type_unsaved() {
    local token="$1"
    tmux send-keys -t "$SESSION" -l "o$token"
    tmux send-keys -t "$SESSION" Escape
    wait_on_pane "$token" 15 "the unsaved line" >/dev/null || return 1
    # `:preserve` rather than a wait on nvim's idle swap flush: the swap is
    # what a restart recovers from, and an acceptance that raced the flush
    # would fail for the clock rather than for the recovery
    type_line ':preserve'
    # and the flush is waited for, not assumed: `type_line` returns once the
    # bytes are handed to tmux, so a caller that killed the engine next was
    # racing nvim's execution of the command its whole recovery depends on.
    # On a loaded host the kill wins, the swap holds nothing, and the leg
    # fails on the recovery notice instead of on the race
    wait_on_pane "$PRESERVED" 15 "the swap flush" >/dev/null || return 1
}

# The recovery a restart owes, from either wedge: a fresh engine, the
# unsaved text back off the swap, and an input path that works again.
assert_restart_recovered() {
    local token="$1" live="$2" modal_title="$3"
    wait_gone "$modal_title" 30 "the modal" >/dev/null || return 1
    # the session's own account of the recovery, and equally the first frame
    # the replacement paints: waiting on it is what keeps the assertions
    # below from reading a screen an engine is still coming up behind
    wait_on_pane "$RECOVERY_NOTICE" 30 "the swap-recovery notice" >/dev/null || return 1
    # and nvim's own multi-line report, which covers the top of the buffer
    # the assertions below have to read, goes with no keypress at all: the
    # redraw that retires it rides the same fold that raised the notice
    wait_gone "$SWAP_REPLAYED" 15 "the swap-recovery report" >/dev/null || return 1
    wait_on_pane "$token" 30 "the unsaved text after the restart" >/dev/null || return 1
    if grep -qF -- "$token" "$ROOT/scratch.txt"; then
        fail "$token is in the file on disk, so its return proves a re-read and not a swap recovery"
        return 1
    fi
    # the row, not the model: the defect was a command line the dead engine
    # owed a `cmdline_hide` for, painted over the replacement's own first
    # frame. A unit pin can say the model no longer holds one; only the pane
    # can say the last row is not still showing it, which is where a user
    # meets it.
    #
    # Any leading `:` and not one command's text: the command line left
    # behind is the one that wedged the engine, which differs per leg and
    # will differ again for the next wedge added here. Naming one command
    # made this a row that could not fail -- the engine hides `:preserve`
    # before it dies, so the string never reached the pane at all.
    local last_row
    last_row=$(pane | grep -v '^$' | tail -1)
    case "$last_row" in
    (:*)
        fail "the last row still reads '$last_row' after the restart, so the dead engine's command line is painted over its replacement"
        return 1
        ;;
    esac
    tmux send-keys -t "$SESSION" -l "o$live"
    tmux send-keys -t "$SESSION" Escape
    wait_on_pane "$live" 15 "typed text after the restart" >/dev/null || return 1
    watch_view "$SESSION" || return 1
    read_engine_pid || return 1
}

# A session whose pane keeps a shell alive after view has left, so the state
# view handed the terminal back in can be read where the user meets it: from
# the shell that gets the tty next.
#
# The three legs above never need this -- they observe view while it runs and
# kill the pane afterwards -- but the whole failure this shape exists for is
# invisible from inside view: a raw-mode alternate screen with nothing left
# running reads to a user as a frozen editor, and only the next occupant of
# the tty can say whether it was handed back.
#
# `stty -g` on both sides of the run rather than a reading of any single
# flag: it is the terminal's own restorable dump, so an exact comparison
# covers raw mode, echo, ISIG and everything else a session could leave
# altered.
start_exit_session() {
    local tag="$1"
    SESSION="view-acc-$$-$tag"
    ROOT=$(mktemp -d "${TMPDIR:-/tmp}/view-acc-$tag-XXXXXX")
    ROOTS+=("$ROOT")
    cp -R "$FIXTURE" "$ROOT/xdg_config_home"
    mkdir -p "$ROOT/xdg_data_home" "$ROOT/xdg_state_home" "$ROOT/xdg_cache_home"
    printf '\n[ai]\nagent = ["%s"]\n' "$STUB_BIN" >>"$ROOT/xdg_config_home/view/view.toml"
    printf '%s\n' "$EXIT_SEED" >"$ROOT/scratch.txt"

    cat >"$ROOT/run.sh" <<EOF
stty -g >"$ROOT/termios.before"
env VIEW_COMPAT_SOCK=$ROOT/compat.sock \
    XDG_CONFIG_HOME=$ROOT/xdg_config_home \
    XDG_DATA_HOME=$ROOT/xdg_data_home \
    XDG_STATE_HOME=$ROOT/xdg_state_home \
    XDG_CACHE_HOME=$ROOT/xdg_cache_home \
    VIEW_LOG=$ROOT/view.log \
    TERM=xterm-256color COLORTERM=truecolor \
    "$VIEW_BIN" "$ROOT/scratch.txt"
printf '%s' "\$?" >"$ROOT/exit.code"
stty -g >"$ROOT/termios.after"
printf '$SHELL_BACK\n'
exec sleep 600
EOF

    tmux kill-session -t "$SESSION" 2>/dev/null || true
    SESSIONS+=("$SESSION")
    tmux new-session -d -s "$SESSION" -x "$COLS" -y "$ROWS" -c "$ROOT" \
        "sh $ROOT/run.sh"
    # the raw byte stream the pane receives, which is where the teardown
    # escapes themselves are provable: tmux acts on them rather than echoing
    # them, so a screen capture can show the outcome but never the sequence
    tmux pipe-pane -o -t "$SESSION" "cat >>$ROOT/pane.raw"

    wait_on_pane "$EXIT_SEED" 30 "the seeded buffer" >/dev/null || return 1
    # the pane runs the shell above, so view is its child rather than the
    # pane process itself
    watch_view "$SESSION" || return 1
    read_engine_pid || return 1
}

# A detachable session named `$DETACH_NAME` in a pane whose shell outlives
# view, under the shipped supervision defaults. Every root it writes, the
# runtime directory included, is the leg's own.
DETACH_NAME=acc
start_detach_session() {
    SESSION="view-acc-$$-detach"
    ROOT=$(mktemp -d "${TMPDIR:-/tmp}/view-acc-detach-XXXXXX")
    ROOTS+=("$ROOT")
    cp -R "$FIXTURE" "$ROOT/xdg_config_home"
    mkdir -p "$ROOT/xdg_data_home" "$ROOT/xdg_state_home" \
        "$ROOT/xdg_cache_home" "$ROOT/run"
    chmod 700 "$ROOT/run"
    printf '%s\n' "$EXIT_SEED" >"$ROOT/scratch.txt"
    DETACH_SOCK=$ROOT/xdg_state_home/view/sessions/$DETACH_NAME.sock
    DETACH_PID_FILE=$ROOT/xdg_state_home/view/sessions/$DETACH_NAME.pid

    cat >"$ROOT/run.sh" <<EOF
env VIEW_COMPAT_SOCK=$ROOT/compat.sock \
    XDG_CONFIG_HOME=$ROOT/xdg_config_home \
    XDG_DATA_HOME=$ROOT/xdg_data_home \
    XDG_STATE_HOME=$ROOT/xdg_state_home \
    XDG_CACHE_HOME=$ROOT/xdg_cache_home \
    XDG_RUNTIME_DIR=$ROOT/run \
    VIEW_LOG=$ROOT/view.log \
    TERM=xterm-256color COLORTERM=truecolor \
    "$VIEW_BIN" --session $DETACH_NAME "$ROOT/scratch.txt"
printf '%s' "\$?" >"$ROOT/exit.code"
printf '$SHELL_BACK\n'
exec sleep 600
EOF

    tmux kill-session -t "$SESSION" 2>/dev/null || true
    SESSIONS+=("$SESSION")
    tmux new-session -d -s "$SESSION" -x "$COLS" -y "$ROWS" -c "$ROOT" \
        "sh $ROOT/run.sh"
    wait_on_pane "$EXIT_SEED" 30 "the seeded buffer" >/dev/null || return 1
    watch_view "$SESSION" || return 1
    [ -s "$DETACH_PID_FILE" ] || {
        fail "the session wrote no pid file at $DETACH_PID_FILE"
        return 1
    }
}

# Opens the agent panel and gets a stub agent genuinely running underneath
# it, so the exit under test is one with both children alive.
open_stub_panel() {
    local start el
    type_line ':View ai'
    wait_on_pane "$TRUST_PROMPT" 30 "the project trust prompt" >/dev/null || return 1
    tmux send-keys -t "$SESSION" -l 'y'
    wait_on_pane "$FOCUSED_TITLE" 30 "the entered agent panel" >/dev/null || return 1
    # a session starts on the first command, never on the panel opening
    tmux send-keys -t "$SESSION" -l 'hello'
    tmux send-keys -t "$SESSION" Enter
    start=$(now)
    while :; do
        STUB_PID=$(pgrep -P "$VIEW_PID" -f "$STUB_BIN" | head -1 || true)
        [ -n "$STUB_PID" ] && return 0
        el=$(elapsed "$start" "$(now)")
        if ! in_range "$el" 0 30; then
            fail "the stub agent never started under view (pid $VIEW_PID), so this leg would prove nothing about orphaned children"
            return 1
        fi
        sleep "$POLL"
    done
}

# Everything view owes the terminal and the process table on its way out,
# asserted from the shell that got the tty back.
assert_exit_was_clean() {
    local want_code="$1" start el code
    wait_on_pane "$SHELL_BACK" 30 "the shell after view left" >/dev/null || return 1

    code=$(cat "$ROOT/exit.code" 2>/dev/null || true)
    if [ "$code" != "$want_code" ]; then
        fail "view left with status ${code:-<none>}, expected $want_code"
        return 1
    fi

    if ! cmp -s "$ROOT/termios.before" "$ROOT/termios.after"; then
        fail "the terminal modes view was handed are not the ones it gave back: $(cat "$ROOT/termios.before") vs $(cat "$ROOT/termios.after")"
        return 1
    fi

    if [ "$(tmux display-message -p -t "$SESSION" '#{alternate_on}')" != 0 ]; then
        fail "the pane is still on the alternate screen, so the shell's own scrollback is behind view's last frame"
        return 1
    fi
    if [ "$(tmux display-message -p -t "$SESSION" '#{cursor_flag}')" != 1 ]; then
        fail "the caret is still hidden, which reads to a user as a terminal that stopped responding"
        return 1
    fi

    # the escapes themselves, off the raw stream: the two readings above are
    # tmux's verdict, and this is the byte sequence that produced it
    grep -qU $'\033\[?1049l' "$ROOT/pane.raw" || {
        fail "no leave-alternate-screen escape ever reached the pty"
        return 1
    }
    # the teardown escapes are matched as contiguous bursts rather than
    # searched for individually: `?25h` alone is written by every frame that
    # has a caret to place, so finding one somewhere in a session's bytes
    # proves nothing about the teardown. Only `restore_bytes` writes these
    # runs back to back, so each match fails the moment a member leaves it.
    grep -qU $'\033\[<u' "$ROOT/pane.raw" || {
        fail "the kitty keyboard protocol was never popped, so a terminal that entered it keeps sending view's key encoding to the shell"
        return 1
    }
    grep -qU $'\033\[?2026l\033\[<u\033\[0 q\033\[H\033\[2J' "$ROOT/pane.raw" || {
        fail "the restore burst (sync-bracket close, kitty keyboard pop, caret shape reset, clear of the frame being left) never reached the pty as one sequence"
        return 1
    }
    # the row count is the pane's, so the park is the one pattern here, and
    # its `?` is written `[?]` because bash reads `\?` as a plain `?` and
    # ERE then takes it for a quantifier on the bracket before it. The caret
    # is parked at column 0 of the bottom row and shown there, which is what
    # keeps the host shell's prompt off row 1 and view's last frame out of
    # the scrollback above it.
    grep -qUE $'\r\033\[[0-9]+B\033\[[?]25h' "$ROOT/pane.raw" || {
        fail "the caret was never parked on the bottom row before the switch back, so the host shell resumes mid-screen over its own scrollback"
        return 1
    }
    grep -qU $'\033\[?25h\033\[?1006l\033\[?1015l\033\[?1003l\033\[?1002l\033\[?1000l\033\[?1004l\033\[?2004l\033\[?1049l\033\[?25h' "$ROOT/pane.raw" || {
        fail "the caret show, the mouse-reporting, focus-reporting and bracketed-paste disables, the switch back and the caret show on the screen the shell resumes on never reached the pty as one sequence"
        return 1
    }

    # nothing view spawned outlives it. Both children are signalled by
    # destructors `std::process::exit` would otherwise skip, so an orphan
    # here is a teardown that did not run rather than one that was slow.
    start=$(now)
    while :; do
        if ! kill -0 "$NVIM_PID" 2>/dev/null && ! kill -0 "$STUB_PID" 2>/dev/null; then
            return 0
        fi
        el=$(elapsed "$start" "$(now)")
        if ! in_range "$el" 0 10; then
            fail "view left children behind after ${el}s: nvim $NVIM_PID $(kill -0 "$NVIM_PID" 2>/dev/null && echo alive || echo gone), agent $STUB_PID $(kill -0 "$STUB_PID" 2>/dev/null && echo alive || echo gone)"
            return 1
        fi
        sleep "$POLL"
    done
}

for tool in tmux awk sed grep pgrep; do
    preflight_only || command -v "$tool" >/dev/null 2>&1 || {
        printf 'FAIL: %s is not on PATH; this acceptance drives a real terminal\n' "$tool" >&2
        exit 1
    }
done
ensure_artifact "$VIEW_BIN" "$TARGET_ROOT/release/view" \
    cargo build --release -p view || exit 1
ensure_artifact "$STUB_BIN" "$TARGET_ROOT/release/view-ai-stub-agent" \
    cargo build --release -p view-ai --features test-support --bin view-ai-stub-agent || exit 1
[ -d "$FIXTURE" ] || {
    printf 'FAIL: the no-plugins fixture is missing at %s\n' "$FIXTURE" >&2
    exit 1
}

READ_NOTICE=$(wedge_arm banner_lead ReadSide)
WRITE_NOTICE=$(wedge_arm banner_lead WriteSide)
DEAD_NOTICE=$(wedge_arm banner_lead Dead)
BUSY_TITLE=$(wedge_arm title ReadSide)
GONE_TITLE=$(wedge_arm title Dead)
INTERRUPT_KEY=$(tmux_named_key "$(const_str "$SUPERVISION_RS" INTERRUPT_NOTATION)")
RESTART_KEY=$(tmux_named_key "$(const_str "$SUPERVISION_RS" RESTART_NOTATION)")
# Only the head of the entered title is ever asserted: the panel is a third
# of this pane wide, so its own framing truncates the title, and the part
# that survives still carries the separator the entered suffix opens with.
# The unfocused title is the agent's name alone, which carries none. The
# panel is waited on before any prompt, so no session exists yet and the
# name is the configured command's.
PANEL_TITLE=$(agent_panel_title '' "$STUB_BIN") || exit 1
FOCUSED_TITLE=$(agent_panel_title focused "$STUB_BIN" | cut -c1-$((${#PANEL_TITLE} + 1)))
case "$FOCUSED_TITLE" in
(*:) ;;
(*)
    printf 'FAIL: the entered agent panel title no longer opens with the name and its separator (%s), so a truncated title cannot be told from the unfocused one\n' \
        "${FOCUSED_TITLE:-nothing this can read}" >&2
    exit 1
    ;;
esac
TRUST_PROMPT=$(grep -oE '"Trust \{\}' "$AI_UPDATE_RS" | sed -E 's/"(.*)\{\}/\1/') || true
[ -n "$TRUST_PROMPT" ] || {
    printf 'FAIL: the AI trust prompt is not built from a literal in %s any more\n' "$AI_UPDATE_RS" >&2
    exit 1
}
STUB_PID=""

WEDGE_THRESHOLD=$(const_secs "$HEARTBEAT_RS" HEARTBEAT_WEDGE_THRESHOLD)
PROBE_INTERVAL=$(const_secs "$HEARTBEAT_RS" HEARTBEAT_PROBE_INTERVAL)
MODAL_THRESHOLD=$(const_secs "$SUPERVISION_RS" ENGINE_BUSY_MODAL_THRESHOLD)
INTERRUPT_WINDOW=$(const_secs "$SUPERVISION_RS" INTERRUPT_REACTION_WINDOW)
WRITER_THRESHOLD=$(const_secs "$STALL_RS" WRITER_STALL_THRESHOLD)

# A verdict cannot be reached before its own threshold, and is owed no
# sooner than the next reading after it: one probe interval for the read
# side, whose cadence is what looks again, and one observation for the
# write side, whose deadline is exact. The slack on top is this script's
# own -- the poll granularity above, plus the paint that follows the fold.
# The lower bounds carry half a second of the same slack in the other
# direction: each is timed from a keystroke sent before the loop anchors
# the condition, so a measurement can only run long, and the tolerance
# exists for the rounding, never to forgive a verdict reached early.
OBSERVATION_SLACK=0.5
BANNER_MIN=$(awk -v t="$WEDGE_THRESHOLD" -v s="$OBSERVATION_SLACK" 'BEGIN { printf "%.1f", t - s }')
BANNER_MAX=$(plus "$((WEDGE_THRESHOLD + PROBE_INTERVAL))" "$OBSERVATION_SLACK")
WRITE_MIN=$(awk -v t="$WRITER_THRESHOLD" -v s="$OBSERVATION_SLACK" 'BEGIN { printf "%.1f", t - s }')
WRITE_MAX=$(plus "$WRITER_THRESHOLD" 3)
# measured from the banner, which is itself observed up to one poll after
# the fold anchored the episode the modal's own threshold runs from
MODAL_MIN=$(awk -v t="$MODAL_THRESHOLD" 'BEGIN { printf "%.1f", t - 1 }')
MODAL_MAX=$(plus "$MODAL_THRESHOLD" 2.5)
INTERRUPT_MIN=$(awk -v w="$INTERRUPT_WINDOW" 'BEGIN { printf "%.1f", w - 0.5 }')
INTERRUPT_MAX=$(plus "$INTERRUPT_WINDOW" 3)
# a closed connection spends no patience at all, so both annunciators are
# owed on the same observation that saw it close
DEAD_MAX=2.5

# nvim's own wording for a swap file it replayed. The engine is pinned, so
# this is as fixed as the constants above, and a restart that recovered
# nothing prints something else.
SWAP_REPLAYED='Recovery completed'

# nvim's own acknowledgement of `:preserve`, and the cue that the swap file
# a restart recovers from actually holds the unsaved line.
PRESERVED='File preserved'

# The line view itself raises once its replacement engine has replayed a swap
# file, and the whole reason the report above comes down without a keypress
# (see `swap_recovery_notice`). Held to the source's own wording by the same
# rule as everything else asserted here.
RECOVERY_NOTICE='Unsaved changes recovered for'
grep -qF -- "$RECOVERY_NOTICE" "$SUPERVISION_RS" || {
    printf 'FAIL: a recovery no longer reports "%s" in %s\n' "$RECOVERY_NOTICE" "$SUPERVISION_RS" >&2
    exit 1
}

# The clause the modal adds once an interrupt has gone unanswered for longer
# than a reply could still be in flight. Held to the source's own wording by
# the same rule as everything else asserted here. Its tail is the needle: the
# modal wraps its message, and the tail is the part one row always shows
# whole.
INTERRUPT_UNANSWERED='nothing has answered since'
grep -qF -- "$INTERRUPT_UNANSWERED" "$SUPERVISION_RS" || {
    printf 'FAIL: the modal no longer reports "%s" in %s\n' "$INTERRUPT_UNANSWERED" "$SUPERVISION_RS" >&2
    exit 1
}

# Both wedges spin unconditionally, with no duration bound of their own.
#
# A bound is what a bounded loop has to read a clock to enforce, and the
# clock it reads is monotonic while every wait that bounds this leg is wall
# time. A host that stops the first parts them: a 120 s `vim.uv.hrtime()`
# budget in this shape was measured taking 411 s of wall on dev-macos, whose
# maintenance sleeps the run now holds an assertion against (`artifacts.sh`).
# The assertion is the fix for the parting; dropping the bound is what keeps
# the wedge from depending on a clock at all, on any host that ever stops
# one. An unbounded loop reads none.
#
# Nothing is lost by dropping it. What ends each wedge is the recovery under
# test, and the property the bound was there for -- that a loop which simply
# finished can never be mistaken for one a recovery ended -- is strictly
# stronger here, since a loop with no exit condition cannot finish. A leg
# that fails before its recovery leaves the engine spinning, which the
# script's own cleanup kills along with every other engine it started.
#
# A Lua `while` pumps nothing: an engine inside one answers neither the
# liveness probe nor the interrupt, which is the wedge class the restart
# exists for.
LUA_WEDGE=':lua while true do end'
# A Vimscript `while`, whose break check pumps the event loop: it stops
# answering the probe just the same, and it is the wedge class `<C-c>`
# reaches, so it is what proves the modal's first choice recovers anything.
VIM_WEDGE=':while 1 | endwhile'

detach_note || exit 1

preflight_done

printf 'view acceptance: supervision (%s, %s, %sx%s)\n' \
    "${VIEW_BIN#"$REPO_ROOT/"}" "$(nvim --version | head -1)" "$COLS" "$ROWS"

CURRENT_LEG='read-side-lua'
start_session lua 'acceptance seed line'
UNSAVED="UNSAVED-LUA-$$"
type_unsaved "$UNSAVED"
type_line "$LUA_WEDGE"
banner=$(wait_on_pane "$READ_NOTICE" 20 "the read-side banner")
assert_within "$banner" "$BANNER_MIN" "$BANNER_MAX" "the read-side banner"
modal=$(wait_on_pane "$BUSY_TITLE" 40 "the busy modal")
assert_within "$modal" "$MODAL_MIN" "$MODAL_MAX" "the busy modal"
tmux send-keys -t "$SESSION" "$INTERRUPT_KEY"
# what the modal owes a wedge the interrupt cannot reach: not silence, but
# the fact that nothing answered it
unanswered=$(wait_on_pane "$INTERRUPT_UNANSWERED" 20 "the unanswered-interrupt line")
assert_within "$unanswered" "$INTERRUPT_MIN" "$INTERRUPT_MAX" "the unanswered-interrupt line"
tmux send-keys -t "$SESSION" "$RESTART_KEY"
assert_restart_recovered "$UNSAVED" "LIVE-LUA-$$" "$BUSY_TITLE"
end_session
printf '[1/7] %-33s ... %s  OK\n' 'read-side wedge (blocked Lua)' \
    "banner at ${banner}s, modal at ${modal}s after it, interrupt unanswered at ${unanswered}s, restart recovers (swap rehydrated)"

CURRENT_LEG='read-side-vimscript'
start_session vim 'acceptance seed line'
type_line "$VIM_WEDGE"
vim_banner=$(wait_on_pane "$READ_NOTICE" 20 "the read-side banner")
assert_within "$vim_banner" "$BANNER_MIN" "$BANNER_MAX" "the read-side banner"
vim_modal=$(wait_on_pane "$BUSY_TITLE" 40 "the busy modal")
assert_within "$vim_modal" "$MODAL_MIN" "$MODAL_MAX" "the busy modal"
interrupt_start=$(now)
tmux send-keys -t "$SESSION" "$INTERRUPT_KEY"
wait_gone "$BUSY_TITLE" 20 "the busy modal" >/dev/null
wait_gone "$READ_NOTICE" 20 "the read-side banner" >/dev/null
LIVE=LIVE-VIM-$$
tmux send-keys -t "$SESSION" -l "o$LIVE"
tmux send-keys -t "$SESSION" Escape
wait_on_pane "$LIVE" 15 "typed text after the interrupt" >/dev/null
recovered=$(elapsed "$interrupt_start" "$(now)")
end_session
printf '      %-33s ... %s  OK\n' 'read-side wedge (Vimscript)' \
    "banner at ${vim_banner}s, modal at ${vim_modal}s after it, interrupt recovers in ${recovered}s"

CURRENT_LEG='dead-connection'
start_session dead 'acceptance seed line'
UNSAVED="UNSAVED-DEAD-$$"
type_unsaved "$UNSAVED"
kill -9 "$NVIM_PID"
dead_notice=$(wait_on_pane "$DEAD_NOTICE" 15 "the dead-connection banner")
dead_modal=$(wait_on_pane "$GONE_TITLE" 15 "the dead-connection modal")
assert_within "$dead_notice" 0 "$DEAD_MAX" "the dead-connection banner"
assert_within "$(plus "$dead_notice" "$dead_modal")" 0 "$DEAD_MAX" "the dead-connection modal"
tmux send-keys -t "$SESSION" "$RESTART_KEY"
assert_restart_recovered "$UNSAVED" "LIVE-DEAD-$$" "$GONE_TITLE"
end_session
printf '[2/7] %-33s ... %s  OK\n' 'dead connection (SIGKILL)' \
    "banner+modal at $(plus "$dead_notice" "$dead_modal")s (Dead skips the grace period), restart recovers, swap rehydrated"

CURRENT_LEG='write-side'
start_session write 'acceptance seed line'
head -c "$PASTE_BYTES" /dev/zero | tr '\0' 'x' >"$ROOT/paste.txt"
# stopped rather than killed: the connection stays open and the peer stops
# reading it, which is the only shape the write watch reports on -- a
# closed connection is the leg above
kill -STOP "$NVIM_PID"
write_start=$(now)
tmux load-buffer -b "view-acc-$$" "$ROOT/paste.txt"
tmux paste-buffer -p -b "view-acc-$$" -t "$SESSION"
# timed from the stop rather than from the paste that follows it, so the
# measurement contains the whole window the loop could have anchored its
# stall in and can only ever read long
wait_on_pane "$WRITE_NOTICE" 25 "the write-side banner" >/dev/null
write_notice=$(elapsed "$write_start" "$(now)")
assert_within "$write_notice" "$WRITE_MIN" "$WRITE_MAX" "the write-side banner"
# the write side outranks the read side while both are true, because a
# writer that stopped delivering is enough on its own to silence the probes
# the read side is waiting on
if holds "$READ_NOTICE" "$(pane)"; then
    fail "the read-side notice is on screen instead of the write side's, which reports the cause" || exit 1
fi
kill -CONT "$NVIM_PID"
end_session
printf '[3/7] %-33s ... %s  OK\n' 'write-side wedge (existing)' \
    "banner at ${write_notice}s (regression check, unchanged)"

# The two legs below are about the exit rather than the wedge: an engine
# that stops is only half the contract, and the half a user meets is what
# the terminal looks like afterwards. Both are run with the panel open and a
# real agent child underneath it, because the exit that stranded a terminal
# in the field was one taken from that state.
CURRENT_LEG='clean-exit'
start_exit_session quit
open_stub_panel
tmux send-keys -t "$SESSION" Escape
type_line ':q'
assert_exit_was_clean 0
end_session
printf '[4/7] %-33s ... %s  OK\n' 'user quit under a live panel' \
    'exits 0, termios identical, alternate screen left, caret shown, no children behind'

# the deaths view does not choose. SIGHUP is the one the field incident was
# diagnosed from -- the link drops, sshd HUPs the session, and the foreground
# job is signalled where it stands -- and SIGTERM is what every supervisor and
# `kill` sends. Handled, each takes the same teardown `:q` does; unhandled,
# each ends the process on a raw-mode alternate screen the user has to repair
# from another shell. Both are run because they arrive through different
# registrations and a handler installed for one proves nothing about the other.
leg=4
for signal in HUP TERM; do
    leg=$((leg + 1))
    CURRENT_LEG="fatal-signal-$signal"
    start_exit_session "signal-$signal"
    open_stub_panel
    tmux send-keys -t "$SESSION" Escape
    kill "-$signal" "$VIEW_PID"
    want=$((128 + $(kill -l "$signal")))
    assert_exit_was_clean "$want"
    end_session
    printf '[%d/7] %-33s ... %s  OK\n' "$leg" "SIG$signal under a live panel" \
        "exits $want, termios identical, alternate screen left, caret shown, no children behind"
done

# A detach leaves a detachable session's server running, and view exits
# cleanly. The shipped default restarts a dead engine without asking, so a
# detach read as a death shows up here as a new server under the same name.
CURRENT_LEG='detach-not-death'
start_detach_session
DETACH_SERVER=$(cat "$DETACH_PID_FILE")
NVIM_PIDS+=("$DETACH_SERVER")
type_line ':View session detach'
if ! wait_on_pane "$SHELL_BACK" 30 "the shell after the detach" >/dev/null; then
    fail "view is still running after the detach, and the pid file names $(cat "$DETACH_PID_FILE" 2>/dev/null || echo 'no server') where it named $DETACH_SERVER" || exit 1
fi
code=$(cat "$ROOT/exit.code" 2>/dev/null || true)
if [ "$code" != 0 ]; then
    fail "view left the detach with status ${code:-<none>}, expected 0" || exit 1
fi
if ! holds "$DETACH_HEAD$DETACH_NAME$DETACH_TAIL" "$(pane)"; then
    fail "view left without the note '$DETACH_HEAD$DETACH_NAME$DETACH_TAIL'" || exit 1
fi
now_server=$(cat "$DETACH_PID_FILE" 2>/dev/null || true)
if [ "$now_server" != "$DETACH_SERVER" ]; then
    fail "the pid file names ${now_server:-no server} after the detach, where it named $DETACH_SERVER: the detach was taken for a death and the server respawned" || exit 1
fi
# `ps` and not `kill -0`, which a zombie answers
case "$(ps -o stat= -p "$DETACH_SERVER" 2>/dev/null | tr -d ' ')" in
('' | Z*)
    fail "the session's server (pid $DETACH_SERVER) stopped with the detach" || exit 1
    ;;
esac
on_socket=$(pgrep -f -- "$DETACH_SOCK" | tr '\n' ' ' || true)
if [ "$on_socket" != "$DETACH_SERVER " ]; then
    fail "the processes on $DETACH_SOCK are '${on_socket% }' after the detach, where only the server $DETACH_SERVER should be" || exit 1
fi
end_session
printf '[7/7] %-33s ... %s  OK\n' 'detach is not a death' \
    "exits 0 with the detach note, the server (pid $DETACH_SERVER) runs on, nothing respawned"
