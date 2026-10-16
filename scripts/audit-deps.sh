#!/usr/bin/env bash
set -euo pipefail
for tool in cargo jq; do
  command -v "$tool" >/dev/null 2>&1 || { echo "AUDIT FAIL: $tool is required" >&2; exit 1; }
done
meta="$(cargo metadata --format-version 1 --no-deps)"
fail=0
check_absent() { # usage: check_absent <crate> <forbidden-dep>
  if jq -e --arg c "$1" --arg d "$2" \
    '.packages[] | select(.name == $c) | .dependencies[] | select(.name == $d)' \
    <<<"$meta" >/dev/null; then
    echo "AUDIT FAIL: $1 must not depend on $2"; fail=1
  fi
}
# view-engine depends on view-core (it decodes redraw batches into
# view-core's UiEvent vocabulary) -- that edge is sanctioned and must stay
# legal. This loop only forbids the reverse: view-core must never depend on
# view-engine, so a later audit sweep must not "fix" the engine->core edge.
for dep in view view-engine view-tui view-surface view-native view-ai view-oracle view-bench rmpv crossterm ratatui tokio async-std smol; do
  check_absent view-core "$dep"
done
# view-bench depends on view-oracle (the scenario drivers drive the same
# PtySession the oracle's own tests use, instead of a second copy of the
# spawn/read/write scaffolding) -- that edge is sanctioned and must stay
# legal. This check only forbids the reverse: view-oracle must never depend
# on view-bench, so a later audit sweep must not "fix" the bench->oracle edge.
check_absent view-oracle view-bench
for dep in view view-engine view-tui view-native view-ai view-oracle view-bench tokio async-std smol; do
  check_absent view-surface "$dep"
done
# the tokio ban keeps view-native and drops view-ai, whose runtime the
# spec's decision log sanctions; view-ai still may not reach the app,
# RPC, or measurement crates
for dep in view view-engine view-tui view-oracle view-bench tokio async-std smol; do
  check_absent view-native "$dep"
done
for dep in view view-engine view-tui view-oracle view-bench; do
  check_absent view-ai "$dep"
done
# the view-native <-> view-ai mutual forbid below is unrelated to tokio
# and stays
check_absent view-native view-ai
check_absent view-ai view-native
for crate in view-core view-engine view-surface view-native view-ai view-oracle view-bench view view-harness view-proc; do
  for dep in crossterm ratatui; do
    check_absent "$crate" "$dep"
  done
done
for crate in view-core view-surface view-native view-ai view-tui view-oracle view-bench view view-harness view-proc; do
  check_absent "$crate" rmpv
done
# arboard is the clipboard worker's local-backend dependency, confined to
# the view bin crate (see crates/view/src/clipboard.rs): every other crate,
# including view-native (which owns the clipboard line-shaping helpers, not
# the system-clipboard call) and view-tui (which owns the OSC 52 escape
# write, not the local read/write), must stay free of it. view-test-support
# is included even though it is a dev-only leaf fixture crate (see its own
# check_dev_only row below): the point of this loop is that arboard has no
# business anywhere outside the bin crate, and a workspace member being
# dev-only elsewhere does not exempt it from that.
for crate in view-core view-engine view-surface view-native view-ai view-tui view-oracle view-bench view-harness view-test-support view-proc; do
  check_absent "$crate" arboard
done
# ureq (the checksummed adapter download), sha2 (its checksum
# verification), and tar/flate2 (its tarball extraction) --
# crates/view-ai/src/provision.rs -- are confined to view-ai the same way
# arboard is confined to the bin above: nothing else in the workspace
# fetches, verifies, or unpacks a downloaded adapter, so none of the four
# has any business appearing anywhere else as a declared dependency.
# view-native reaches flate2 transitively through png, for a picture's
# zlib streams, and never unpacks an adapter with it (see its reach row).
for crate in view-core view-engine view-surface view-native view-tui view-oracle view-bench view view-harness view-test-support view-proc; do
  check_absent "$crate" ureq
  check_absent "$crate" sha2
  check_absent "$crate" tar
  check_absent "$crate" flate2
done
# notify (the out-of-band write watcher, crates/view-ai/src/watch.rs) is
# confined to view-ai the same way ureq/sha2/tar/flate2 above are: nothing
# else in the workspace watches the filesystem, so no other crate has any
# business depending on a watcher backend. No check_transitive_reach row:
# same reasoning as similar's own row below -- every crate depends on
# view-core, not on view-ai, so there is no shared-graph reach to assert.
for crate in view-core view-engine view-surface view-native view-tui view-oracle view-bench view view-harness view-test-support view-proc; do
  check_absent "$crate" notify
done

# nucleo (the picker's matcher engine, spec §18) and grep-searcher/grep-regex
# (the live-grep source's in-process search, ripgrep's own constituent
# crates) are confined to view-native's own matcher worker thread
# (crates/view-native/src/picker/matcher.rs and sources.rs) on the same
# terms as arboard above: view-core stays free of a matching-library
# dependency (its PickerState only ever asks the worker, never matches
# itself), and no other crate needs any of them.
for crate in view-core view-engine view-surface view-ai view-tui view-oracle view-bench view view-harness; do
  check_absent "$crate" nucleo
  check_absent "$crate" grep-searcher
  check_absent "$crate" grep-regex
done
# ignore (the .gitignore-respecting walker) is shared by exactly two
# owners, each walking a project tree with the project's own ignore rules:
# view-native's Files source (crates/view-native/src/picker/sources.rs) and
# view-ai's out-of-band write watcher (crates/view-ai/src/watch.rs), which
# registers a platform watch descriptor per directory and so must skip the
# same build output the picker does. Every other lib crate stays free of it.
for crate in view-core view-engine view-surface view-tui view-oracle view-bench view view-harness; do
  check_absent "$crate" ignore
done
# png, zune-jpeg, gif and image-webp decode pictures for the viewer and the
# previews (crates/view-native/src/image.rs), off the paint loop. Confined to
# view-native on the same terms as nucleo above: the decoded RGBA is all any
# other crate sees.
for crate in view-core view-engine view-surface view-ai view-tui view-oracle view-bench view view-harness view-test-support view-proc; do
  check_absent "$crate" png
  check_absent "$crate" zune-jpeg
  check_absent "$crate" gif
  check_absent "$crate" image-webp
done
# serde + toml exist for the theme cache file, the corpus loader, and the
# [native] table of view.toml, confined to the crates that own a file
# format (view, view-harness, view-native); any other lib crate gaining
# either would let wire/config concerns leak into the pure layers.
# view-native is the one lib crate on that list: view.toml's [native]
# table is a shipping user surface, and parsing it in the bin instead
# would put the schema and its error messages where neither view-native's
# tests nor the oracle can reach them. view-core stays absent regardless,
# so the feature registry it owns remains pure &'static data.
# view-harness is deliberately absent from this loop: cargo
# dependencies are per-package, not per-target, so a bin target inside
# view-oracle (rather than a standalone package) would drag serde into
# the oracle lib's own manifest and fail its own absence check below --
# view-harness exists precisely to be the one non-view package allowed to
# parse TOML, not to be checked for its absence.
# view-ai owns a file format of its own now ([ai]'s table), so it leaves the
# serde/toml absence loop alongside view-native. serde_json gains the loop it
# never had: ACP is JSON-RPC, and the pure layers stay free of that wire
# format the same way they stay free of serde and toml.
for crate in view-core view-engine view-surface view-tui view-oracle view-bench; do
  check_absent "$crate" serde
  check_absent "$crate" toml
  check_absent "$crate" serde_json
done
check_absent view-native serde_json

# similar is view-core's own (and only) production dependency: the diff
# review's hunk engine, which has to run synchronously inside update() on
# the key-dispatch path. Confined to view-core the same way arboard is
# confined to the bin and nucleo to view-native -- the checks in this
# script are deny-lists, so a crate with no row has no check, and without
# this loop a second crate acquiring a diff implementation of its own would
# pass silently while splitting the one place hunk boundaries are decided.
# No check_transitive_reach row to go with it: every crate in the workspace
# depends on view-core, so the resolved graph reaches similar from all of
# them by construction and an allow-list naming all of them would assert
# nothing. The declared-edge loop below is the whole of this confinement.
for crate in view view-engine view-surface view-native view-ai view-tui view-oracle view-bench view-harness view-test-support; do
  check_absent "$crate" similar
done

# view-test-support (the ScratchDir fixture, see its own module doc) is
# dev-only by design: it exists to be pulled in as a [dev-dependencies]
# entry by any crate's own tests, never as a normal dependency of anything
# that ships. check_absent's presence-only test can't express that -- it
# would also reject the legitimate dev-dependency edges view-native and
# view already declare -- so this reads cargo metadata's per-dependency
# `kind` field directly (null for a normal edge, "dev"/"build" otherwise)
# instead.
check_dev_only() { # usage: check_dev_only <crate>
  if jq -e --arg d "$1" \
    '.packages[].dependencies[] | select(.name == $d and .kind != "dev")' \
    <<<"$meta" >/dev/null; then
    echo "AUDIT FAIL: $1 must only appear as a dev-dependency, never a normal or build one"; fail=1
  fi
}
check_dev_only view-test-support

# view-proc is the leaf every crate that spawns a long-lived child depends
# on (crates/view-proc/src/lib.rs: the parent-death signal). It must reach
# nothing else in this workspace, or the direction the rows above enforce
# would simply run through it.
for dep in view view-core view-engine view-surface view-native view-ai view-tui view-oracle view-bench view-harness view-test-support; do
  check_absent view-proc "$dep"
done
# and the crates that spawn no process must not reach it either: view-core
# is pure by spec, and a paint or model crate taking a spawn primitive is
# the purity claim breaking silently rather than at this line. view-native
# runs `git status`, tied and in its own job, through it.
for crate in view-core view-surface view-tui; do
  check_absent "$crate" view-proc
done

# view -> view-oracle exists so the bin crate's live supervision test
# (crates/view/tests/supervision_live.rs) asserts against the oracle's own
# DETECTION_BOUND instead of re-deriving it, and nothing in the shipped
# binary may reach the oracle. check_dev_only above cannot say that: it is a
# statement about every consumer of a crate, and view-bench and view-harness
# hold sanctioned normal edges to view-oracle. This is the same `kind` test
# narrowed to one edge, so the day that dev-dependency is promoted to a
# normal one the audit says so instead of shipping the oracle in the editor.
check_edge_dev_only() { # usage: check_edge_dev_only <crate> <dep>
  if jq -e --arg c "$1" --arg d "$2" \
    '.packages[] | select(.name == $c) | .dependencies[] | select(.name == $d and .kind != "dev")' \
    <<<"$meta" >/dev/null; then
    echo "AUDIT FAIL: $1 may depend on $2 only as a dev-dependency, never a normal or build one"; fail=1
  fi
}
check_edge_dev_only view view-oracle

# view-harness is bin-only (the corpus loader + oracle/bench runner CLIs);
# the dependency graph only ever points into it (view-harness ->
# view-oracle, view-harness -> view-bench -- the bench bin drives
# view-bench's scenario matrix while owning the TOML baseline I/O
# view-bench itself must stay free of), never out. Nothing else may
# depend on it.
for crate in view view-core view-engine view-tui view-surface view-native view-ai view-oracle view-bench; do
  check_absent "$crate" view-harness
done

# Resolved-graph check: cargo metadata --no-deps (used by check_absent above)
# only sees each package's own declared manifest edges, so a forbidden
# runtime crate pulled in transitively through some unrelated dependency
# would be invisible to it. `cargo tree -i` walks the fully resolved
# dependency graph in reverse from the forbidden crate, catching a leak
# check_absent cannot.
check_transitive_reach() { # usage: check_transitive_reach <forbidden-dep> [allowed-workspace-member ...]
  local dep="$1"
  shift
  local allowed=("$@")
  local out
  out="$(cargo tree -i "$dep" -e normal --prefix none 2>/dev/null)" || true
  # only local path+file packages are this workspace's members; an external
  # crates.io dependent elsewhere in the same reverse tree isn't ours to
  # gate
  local reachers
  # `|| true`: grep legitimately finds nothing when a forbidden crate is
  # unreachable from the workspace at all (the desired outcome for the
  # async-runtime crates), and pipefail must not treat that "no match" as a
  # script-ending failure
  reachers="$(grep -E ' \(/.*\)$' <<<"$out" | awk '{print $1}' | sort -u || true)"
  local member
  while IFS= read -r member; do
    [ -z "$member" ] && continue
    local ok=0
    for a in "${allowed[@]}"; do
      [ "$member" = "$a" ] && ok=1 && break
    done
    if [ "$ok" -eq 0 ]; then
      echo "AUDIT FAIL: $dep is transitively reachable from $member (resolved graph); only [${allowed[*]:-nothing}] may reach it"
      fail=1
    fi
  done <<<"$reachers"
}
# view-oracle reaches rmpv transitively through view-engine (Engine,
# EngineHandle, eval_str): a deliberate, named policy change -- the oracle's
# own API stays rmpv-free (typed probes only, see src/lib.rs's module
# docs), but its Cargo.toml now has a normal (not dev) dependency edge to
# view-engine, so the resolved graph legitimately reaches rmpv through it.
# view-bench and view-harness reach the same rmpv edge one hop further out,
# through their own sanctioned dependency on view-oracle; neither one's own
# API exposes rmpv the same way view-oracle's does not.
check_transitive_reach rmpv view-engine view view-oracle view-bench view-harness
# view-harness is the corpus loader's sanctioned TOML/serde home (see the
# check_absent loop above): its dependency on view-oracle is what makes the
# resolved graph legitimately reach these two through it, same shape as the
# rmpv widening just above. serde/toml also gain view-ai here because its
# manifest now declares both. serde_json had no line at all; view-harness
# already reaches it through the corpus loader, and view reaches it through
# view-ai.
check_transitive_reach serde      view view-harness view-native view-ai
check_transitive_reach toml       view view-harness view-native view-ai
check_transitive_reach serde_json view view-harness view-ai
check_transitive_reach crossterm view-tui view
check_transitive_reach ratatui view-tui view
check_transitive_reach arboard view
# grep-searcher/grep-regex back the live-grep source's in-process search
# (see the nucleo/ignore confinement loop above); view depends on
# view-native (the Executor glue crate), so the resolved graph legitimately
# reaches them through that sanctioned edge.
check_transitive_reach grep-searcher view-native view
check_transitive_reach grep-regex view-native view
check_transitive_reach tokio view view-ai
# ureq (rustls/ring), sha2, and tar/flate2 are view-ai's own additions
# (crates/view-ai/src/provision.rs); view reaches all four transitively
# through its sanctioned view-ai edge, the same shape as the tokio row
# just above.
check_transitive_reach ureq   view-ai view
check_transitive_reach sha2   view-ai view
check_transitive_reach tar    view-ai view
# png reaches flate2 for its zlib streams, so the picture decoder in
# view-native reaches it too; view-native still declares no edge to it.
check_transitive_reach flate2 view-ai view-native view
# the picture decoders, reached by view through its view-native edge
check_transitive_reach png        view-native view
check_transitive_reach zune-jpeg  view-native view
check_transitive_reach gif        view-native view
check_transitive_reach image-webp view-native view
check_transitive_reach async-std
check_transitive_reach smol
exit $fail
