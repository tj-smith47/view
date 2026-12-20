#!/usr/bin/env bash
#
# Runs every acceptance script through its reads out of the source, with no
# build, no terminal and no engine (`VIEW_ACCEPTANCE_PREFLIGHT=1`, see
# `scripts/acceptance/artifacts.sh`). The scripts themselves drive a terminal
# and run on a hosted runner alone, so a needle the source stopped carrying
# used to wait there for the next push.
#
# Every script calls `preflight_done`, and a run passes only on the
# `preflight ok` line that call alone prints, so a script that leaves early
# through a skip is reported by name.
set -euo pipefail

ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)

# the acceptance jobs run on Linux runners alone, and the needles they read
# are the same text on every host
case "$(uname -s)" in
(Linux) ;;
(*)
    printf 'acceptance preflight: skipped on %s, where no acceptance job runs\n' "$(uname -s)"
    exit 0
    ;;
esac

status=0
ran=0
for script in "$ROOT"/scripts/acceptance/*.sh; do
    name=${script#"$ROOT/"}
    base=$(basename -- "$script")
    case "$base" in
    (artifacts.sh) continue ;;
    esac
    if ! grep -qE '^[[:space:]]*preflight_done[[:space:]]*$' "$script"; then
        printf 'FAIL: %s never calls preflight_done\n' "$name" >&2
        status=1
        continue
    fi
    # a real run's marker would make preflight_done refuse, which is the
    # leak it exists to catch and no fault of the script
    if ! out=$(env -u VIEW_ACCEPTANCE_REQUIRE VIEW_ACCEPTANCE_PREFLIGHT=1 bash "$script" 2>&1); then
        printf 'FAIL: %s stopped before its legs:\n%s\n' "$name" "$out" >&2
        status=1
    elif ! grep -qxF -- "preflight ok: $base" <<<"$out"; then
        printf 'FAIL: %s exited before preflight_done:\n%s\n' "$name" "$out" >&2
        status=1
    fi
    ran=$((ran + 1))
done
if [ "$status" -eq 0 ]; then
    printf 'acceptance preflight: %s scripts read every needle they assert\n' "$ran"
fi
exit "$status"
