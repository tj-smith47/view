#!/usr/bin/env bash
#
# Detachable sessions through a real terminal: a detach keeps the editor and
# its unsaved text, a reattach brings back the screen, thirty round trips
# leave one editor and no stray client, a kill leaves nothing, and a lost
# terminal keeps the session.
#
# Each leg runs on a session of this host and on one of a far host. The far
# host is the committed stand-in ssh client, `fake-ssh-forward`, which runs
# the far editor locally under a runtime directory and state home of its own
# and serves the socket forward as a local relay, so no sshd is needed.
#
# Every root view writes under is a scratch directory of the run: the four
# XDG homes, the runtime directory and the far host's pair.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd -- "$SCRIPT_DIR/../.." && pwd)
# shellcheck source=scripts/acceptance/artifacts.sh
. "$SCRIPT_DIR/artifacts.sh"
VIEW_BIN=${VIEW_BIN:-$TARGET_ROOT/release/view}
FIXTURE=$REPO_ROOT/compat/fixtures/minimal
FORWARD_FIXTURE=$REPO_ROOT/scripts/test-fixtures/fake-ssh-forward

COLS=120
ROWS=40
# read by the wait helpers in artifacts.sh
# shellcheck disable=SC2034
POLL=0.25
WAIT_SECS=30
CYCLES=30
NAME=work
FAR_HOST=devbox

SESSIONS=()
ROOTS=()
SERVER_PIDS=()
SESSION=""
RUN_TAG=""
ROOT=""
MODE=""
CURRENT_LEG=startup
DUMP_DIR=$(dump_dir view-reattach)

# Every editor a session of this run started, every forward, and every view
# client, by pid; then the sessions by name and the roots.
cleanup() {
    local code=$? pid session root
    reap_views || code=1
    for root in ${ROOTS[@]+"${ROOTS[@]}"}; do
        for pid in $(cat "$root"/state/view/sessions/*.pid \
            "$root"/far-state/view/sessions/*.pid "$root/forwards" \
            2>/dev/null || true); do
            SERVER_PIDS+=("$pid")
        done
    done
    for pid in ${SERVER_PIDS[@]+"${SERVER_PIDS[@]}"}; do
        kill -9 "$pid" 2>/dev/null || true
    done
    for session in ${SESSIONS[@]+"${SESSIONS[@]}"}; do
        tmux kill-session -t "$session" 2>/dev/null || true
    done
    for root in ${ROOTS[@]+"${ROOTS[@]}"}; do
        [ -n "$root" ] && rm -rf "$root"
    done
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
    local dump="$DUMP_DIR/$MODE-$CURRENT_LEG.pane"
    pane >"$dump" 2>/dev/null || true
    printf 'FAIL [%s %s]: %s\n' "$MODE" "$CURRENT_LEG" "$1" >&2
    printf '      pane dump: %s\n' "$dump" >&2
    if [ -n "${ROOT:-}" ] && [ -f "$ROOT/view.log" ]; then
        cp "$ROOT/view.log" "$DUMP_DIR/$MODE-$CURRENT_LEG.log" 2>/dev/null || true
        printf '      view log:  %s\n' "$DUMP_DIR/$MODE-$CURRENT_LEG.log" >&2
    fi
    return 1
}

# The directory the session's socket and pid file are in: this host's state
# home, or the far host's.
sessions_dir() {
    case "$MODE" in
    (local) printf '%s/state/view/sessions' "$ROOT" ;;
    (remote) printf '%s/far-state/view/sessions' "$ROOT" ;;
    esac
}
sock() { printf '%s/%s.sock' "$(sessions_dir)" "$NAME"; }
pid_file() { printf '%s/%s.pid' "$(sessions_dir)" "$NAME"; }
server_pid() { cat "$(pid_file)" 2>/dev/null || true; }

# How the session is named on view's command line.
target() {
    case "$MODE" in
    (local) printf '%s' "$NAME" ;;
    (remote) printf '%s:%s' "$FAR_HOST" "$NAME" ;;
    esac
}

# The pids of every process whose command line names the session's socket:
# the editor, and on the far host case every forward that reaches it.
on_socket() { pgrep -f -- "$(sock)" || true; }

# A fresh root: the fixture config, the XDG homes, the runtime directory,
# the far host's pair, and `ssh` resolving to the stand-in client.
make_root() {
    ROOT=$(mktemp -d "$(scratch_root)/view-ra-XXXXXX")
    ROOTS+=("$ROOT")
    cp -R "$FIXTURE" "$ROOT/cfg"
    mkdir -p "$ROOT/data" "$ROOT/state" "$ROOT/cache" "$ROOT/run" \
        "$ROOT/far-run" "$ROOT/far-state" "$ROOT/bin"
    chmod 700 "$ROOT/run" "$ROOT/far-run"
    ln -sn "$FORWARD_FIXTURE" "$ROOT/bin/ssh"
    : >"$ROOT/forwards"
    # one view run: its environment, the arguments it is given, and a line
    # naming the run once view has handed the terminal back, read from the
    # shell that keeps the pane open
    cat >"$ROOT/run.sh" <<EOF
tag=\$1
shift
env PATH="$ROOT/bin:\$PATH" \
    XDG_CONFIG_HOME="$ROOT/cfg" \
    XDG_DATA_HOME="$ROOT/data" \
    XDG_STATE_HOME="$ROOT/state" \
    XDG_CACHE_HOME="$ROOT/cache" \
    XDG_RUNTIME_DIR="$ROOT/run" \
    FAKE_SSH_FAR_RUNTIME="$ROOT/far-run" \
    FAKE_SSH_FAR_STATE="$ROOT/far-state" \
    FAKE_SSH_FORWARD_PIDS="$ROOT/forwards" \
    VIEW_COMPAT_SOCK="$ROOT/compat.sock" \
    VIEW_LOG="$ROOT/view.log" \
    TERM=xterm-256color COLORTERM=truecolor \
    "$VIEW_BIN" "\$@"
printf 'VIEW-LEFT-%s status %s\n' "\$tag" "\$?"
exec sleep 600
EOF
}

# `view ARGS` with no terminal, under the root's environment.
view_cli() {
    env PATH="$ROOT/bin:$PATH" \
        XDG_CONFIG_HOME="$ROOT/cfg" \
        XDG_DATA_HOME="$ROOT/data" \
        XDG_STATE_HOME="$ROOT/state" \
        XDG_CACHE_HOME="$ROOT/cache" \
        XDG_RUNTIME_DIR="$ROOT/run" \
        FAKE_SSH_FAR_RUNTIME="$ROOT/far-run" \
        FAKE_SSH_FAR_STATE="$ROOT/far-state" \
        FAKE_SSH_FORWARD_PIDS="$ROOT/forwards" \
        "$VIEW_BIN" "$@" </dev/null
}

# A tmux session of its own for the leg, running one view with `args`.
open_leg() {
    local leg="$1" tag="$2"
    shift 2
    SESSION="view-acc-$$-$MODE-$leg"
    SESSIONS+=("$SESSION")
    RUN_TAG=$tag
    tmux new-session -d -s "$SESSION" -x "$COLS" -y "$ROWS" -c "$ROOT" \
        sh "$ROOT/run.sh" "$tag" "$@"
}

# The same pane running another view, once the last one has left.
rerun() {
    local tag="$1"
    shift
    RUN_TAG=$tag
    tmux respawn-pane -k -t "$SESSION" sh "$ROOT/run.sh" "$tag" "$@"
}

# Whether `pid` is a process that has not exited. A zombie answers
# `kill -0`, and an editor killed outright stays one until it is reaped.
running() {
    case "$(ps -o stat= -p "$1" 2>/dev/null | tr -d ' ')" in
    ('' | Z*) return 1 ;;
    (*) return 0 ;;
    esac
}

has_server() { [ -n "$(server_pid)" ] && running "$(server_pid)"; }

# Starts the session in the leg's own tmux session and types two unsaved
# lines, so the cursor stands on the second.
start_with_unsaved() {
    local leg="$1" args
    case "$MODE" in
    (local) args=(--session "$NAME") ;;
    (remote) args=(--remote "$FAR_HOST" --session "$NAME") ;;
    esac
    open_leg "$leg" "$leg-start" "${args[@]}"
    wait_succeeds "the session's server, in $(pid_file)" has_server || return 1
    watch_view "$SESSION" || return 1
    SERVER_PIDS+=("$(server_pid)")
    # keys typed before the first settled frame are not the editor's yet
    wait_on_pane '[No Name]' "$WAIT_SECS" "the empty buffer" >/dev/null || return 1
    send_text "i$TOKEN_ONE"
    send_key Enter
    send_text "$TOKEN_TWO"
    send_key Escape
    wait_on_pane "$TOKEN_TWO" "$WAIT_SECS" "the typed text" >/dev/null || return 1
    holds "$TOKEN_ONE" "$(pane)" || {
        fail "the first typed line '$TOKEN_ONE' is not on screen before the detach"
        return 1
    }
}

# Detaches the view in the current pane and waits until it has handed the
# terminal back with the detach note and exit status 0.
detach() {
    local client="$VIEW_PID"
    send_text ':View session detach'
    send_key Enter
    wait_on_pane "VIEW-LEFT-$RUN_TAG status 0" "$WAIT_SECS" "view leaving with status 0 after the detach" >/dev/null || return 1
    holds "$DETACH_HEAD$(target)$DETACH_TAIL" "$(pane)" || {
        fail "view left without the note '$DETACH_HEAD$(target)$DETACH_TAIL'"
        return 1
    }
    wait_succeeds "view (pid $client) exiting after the detach" gone "$client" || return 1
}

# Attaches to the session in the current pane with `view --connect`.
connect() {
    local tag="$1"
    rerun "$tag" --connect "$(target)"
    wait_on_pane "$TOKEN_TWO" "$WAIT_SECS" "the unsaved text after the reattach" >/dev/null || return 1
    watch_view "$SESSION" || return 1
}

# The screen a reattach owes: both unsaved lines, and the cursor on the
# second of them.
assert_screen_restored() {
    local screen row
    screen=$(pane)
    holds "$TOKEN_ONE" "$screen" || {
        fail "the first unsaved line '$TOKEN_ONE' is not on screen after the reattach"
        return 1
    }
    row=$(tmux display-message -p -t "$SESSION" '#{cursor_y}')
    holds "$TOKEN_TWO" "$(printf '%s\n' "$screen" | sed -n "$((row + 1))p")" || {
        fail "the cursor is on row $((row + 1)), which does not hold the line it was on before the detach ('$TOKEN_TWO')"
        return 1
    }
}

# The server is the one the pid file named at the start, and it runs.
assert_server_kept() {
    local want="$1" now_pid
    now_pid=$(server_pid)
    if [ "$now_pid" != "$want" ]; then
        fail "the pid file names ${now_pid:-no server} where the session started on $want"
        return 1
    fi
    running "$want" || {
        fail "the session's server (pid $want) is not running"
        return 1
    }
}

# The pids the forwards wrote that are still running.
live_forwards() {
    local pid alive=""
    for pid in $(cat "$ROOT/forwards" 2>/dev/null || true); do
        running "$pid" && alive="$alive $pid"
    done
    printf '%s' "$alive"
}
no_live_forward() { [ -z "$(live_forwards)" ]; }

leg_detach() {
    CURRENT_LEG=detach
    start_with_unsaved detach || return 1
    SERVER=$(server_pid)
    detach || return 1
    assert_server_kept "$SERVER" || return 1
    local listed
    listed=$(view_cli --list ${LIST_HOST:+"$LIST_HOST"}) || {
        fail "view --list ${LIST_HOST:-}failed"
        return 1
    }
    case "$listed" in
    (*"$NAME   pid $SERVER "*"1 unsaved"*detached*) ;;
    (*)
        fail "view --list does not show '$NAME' as pid $SERVER, 1 unsaved, detached: '$listed'"
        return 1
        ;;
    esac
    pass "the server (pid $SERVER) runs on and view --list shows 1 unsaved"
}

leg_reattach() {
    CURRENT_LEG=reattach
    connect reattach-1 || return 1
    assert_screen_restored || return 1
    assert_server_kept "$SERVER" || return 1
    pass "view --connect $(target) shows both unsaved lines with the cursor where it was"
}

leg_cycles() {
    CURRENT_LEG=cycles
    local i=1 clients=() pid alive matched
    detach || return 1
    while [ "$i" -le "$CYCLES" ]; do
        connect "cycle-$i" || return 1
        clients+=("$VIEW_PID")
        detach || return 1
        i=$((i + 1))
    done
    alive=""
    for pid in ${clients[@]+"${clients[@]}"}; do
        running "$pid" && alive="$alive $pid"
    done
    if [ -n "$alive" ]; then
        fail "view clients outlived their detach:$alive"
        return 1
    fi
    if [ "$MODE" = remote ]; then
        wait_succeeds "every forward ending (still running:$(live_forwards))" no_live_forward || return 1
    fi
    matched=$(on_socket | tr '\n' ' ')
    if [ "$matched" != "$SERVER " ]; then
        fail "after $CYCLES detach and reattach cycles the processes on $(sock) are '${matched% }', where only the server $SERVER should be"
        return 1
    fi
    assert_server_kept "$SERVER" || return 1
    pass "$CYCLES cycles leave the one server (pid $SERVER), no view client and no forward"
}

nothing_on_socket() { [ -z "$(on_socket)" ] && ! running "$SERVER"; }

leg_kill() {
    CURRENT_LEG='kill'
    local out
    out=$(view_cli --kill "$(target)" --force 2>&1) || {
        fail "view --kill $(target) --force failed: $out"
        return 1
    }
    wait_succeeds "the server (pid $SERVER) and every process on $(sock) ending after view --kill" nothing_on_socket || return 1
    if [ -e "$(sock)" ] || [ -e "$(pid_file)" ]; then
        fail "view --kill left $(ls "$(sessions_dir)" | tr '\n' ' ')in $(sessions_dir)"
        return 1
    fi
    if [ "$MODE" = remote ]; then
        wait_succeeds "every forward ending (still running:$(live_forwards))" no_live_forward || return 1
    fi
    pass "view --kill $(target) --force leaves no process, socket or pid file"
}

leg_lost_terminal() {
    CURRENT_LEG=lost-terminal
    local client
    start_with_unsaved lost || return 1
    SERVER=$(server_pid)
    client=$VIEW_PID
    tmux kill-session -t "$SESSION"
    wait_succeeds "view (pid $client) exiting with its terminal" gone "$client" || return 1
    assert_server_kept "$SERVER" || return 1
    open_leg lost-again lost-connect --connect "$(target)"
    wait_on_pane "$TOKEN_TWO" "$WAIT_SECS" "the unsaved text after the reattach" >/dev/null || return 1
    watch_view "$SESSION" || return 1
    assert_screen_restored || return 1
    pass "a killed terminal leaves the server (pid $SERVER), and view --connect brings the screen back"
}

for tool in tmux awk sed grep pgrep python3; do
    preflight_only || command -v "$tool" >/dev/null 2>&1 || {
        printf 'FAIL: %s is not on PATH; this acceptance drives a real terminal\n' "$tool" >&2
        exit 1
    }
done
ensure_artifact "$VIEW_BIN" "$TARGET_ROOT/release/view" \
    cargo build --release -p view || exit 1
[ -d "$FIXTURE" ] || {
    printf 'FAIL: the no-plugins fixture is missing at %s\n' "$FIXTURE" >&2
    exit 1
}
detach_note || exit 1

preflight_done

printf 'view acceptance: reattach (%s, %s, %sx%s)\n' \
    "${VIEW_BIN#"$REPO_ROOT/"}" "$(nvim --version | head -1)" "$COLS" "$ROWS"

for MODE in local remote; do
    LIST_HOST=""
    case "$MODE" in
    (local) printf 'a session on this host\n' ;;
    (remote)
        LIST_HOST=$FAR_HOST
        printf 'a session on %s, through the stand-in ssh client\n' "$FAR_HOST"
        ;;
    esac
    TOKEN_ONE="FIRST-UNSAVED-$$-$MODE"
    TOKEN_TWO="SECOND-UNSAVED-$$-$MODE"
    make_root
    leg_detach || exit 1
    leg_reattach || exit 1
    leg_cycles || exit 1
    leg_kill || exit 1
    leg_lost_terminal || exit 1
done
printf 'view acceptance: reattach OK\n'
