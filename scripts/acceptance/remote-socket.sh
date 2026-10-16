#!/usr/bin/env bash
#
# Remote socket acceptance: a remote spawn through the system ssh client to
# a real host, whose editor binds the socket view places for it, cannot bind
# it, cannot bind it after a flood of standard error, cannot listen
# anywhere, or hangs on the start-up sweep's check of a dead socket. The
# engine suite drives the same cases through the committed stand-in client;
# this leg runs them through a real sshd.
#
# VIEW_REMOTE_HOST names the host, which has to answer ssh without a prompt.
# Without it the leg announces a skip and exits 0. VIEW_REMOTE_NVIM is the
# host's editor, `nvim` by default; give its full path where the host's
# non-login shell has no PATH entry for it. The host needs python3 for the
# hang case's plants.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd -- "$SCRIPT_DIR/../.." && pwd)
# shellcheck source=scripts/acceptance/artifacts.sh
. "$SCRIPT_DIR/artifacts.sh"
FIXTURES=$REPO_ROOT/scripts/test-fixtures

if [ -z "${VIEW_REMOTE_HOST:-}" ]; then
    echo "remote-socket: SKIP (set VIEW_REMOTE_HOST to a host that answers ssh)"
    exit 0
fi
export VIEW_REMOTE_NVIM=${VIEW_REMOTE_NVIM:-nvim}

# made by mkdir, which refuses one already there, so the cleanup only ever
# removes the leg's own; `rt` is its runtime directory on the host, and the
# directories the far side's editors leave go with it
remote_dir=/tmp/view-socket.$$
ssh -o BatchMode=yes "$VIEW_REMOTE_HOST" "mkdir -m 700 '$remote_dir' '$remote_dir/rt'"
cleanup() {
    ssh -o BatchMode=yes "$VIEW_REMOTE_HOST" "rm -rf '$remote_dir'" || true
}
trap cleanup EXIT
scp -q "$FIXTURES/nvim-unbindable" "$FIXTURES/nvim-refusing" "$FIXTURES/nvim-hanging" \
    "$VIEW_REMOTE_HOST:$remote_dir/"
export VIEW_REMOTE_FIXTURES=$remote_dir

printf 'view acceptance: remote socket (%s, %s)\n' "$VIEW_REMOTE_HOST" "$VIEW_REMOTE_NVIM"
cd "$REPO_ROOT"
set +e
cargo test -p view-engine --test remote_host -- --ignored
code=$?
set -e
echo "remote-socket exit: $code"
exit "$code"
