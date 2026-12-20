# Pending GHA verification

These are NOT bugs and NOT deferrable defects — they are verifications that
structurally need a GitHub Actions run to produce their evidence: a real
runner, published Actions, uploaded artifacts. Nothing local can stand in
for them, so they live here rather than in `known-bugs.md`, which tracks
findings that must be drained before work is called done.

One line per item, keyed to the run that proves it. A drained item is
deleted, with the run id going into the commit that deletes it; the history
of how a red run was fixed lives in the commit subjects.
- gh-macos `picker.minimal.first_page_p50_ms` read 12.2843 against its 4.5053 bar in Bench 50649968566, after the submit-hold fix: open as a task.
- gh-linux and gh-macos `reattach.user`: seated from the artifacts of Bench 50649968566; the gate legs stop reporting GATE COVERAGE FAIL: the next Bench run on master after the seat commit.
- media_pane live tests skip on macOS and Windows (they ran on gh-linux with libmpv required, run 50683990221): the first run whose macOS and Windows legs reach media_pane.

- The release workflow's Windows bundle unpacks the engine zip with the system tar in `package-bundle.sh` (the CI leg did, run 50683990221): the first tag.

## From the CI and test change (78abbdbf), 2026-12-18

- [ ] ci / ubuntu-latest: terminfo_dirs_follow_the_engine ran and did not skip (the unshare step worked after the apparmor sysctl, run 50683990221; view-tui tests did not run).
- [ ] ci / ubuntu-latest: `gh` is preinstalled (no step prints it; Chrome 159 at /usr/bin/google-chrome and the real-Chrome test passed in run 50683990221 after timing out once in 50649968565).
- [ ] ci / all three legs: each finishes inside the 120-minute bound; mappings_live keys_typed_ahead_after_a_users_mapping_never_edit_the_buffer passes with the 4000 ms pause, and media_pane's Esc case passes on the Linux leg with libmpv.
- [ ] ci / windows-latest: lifecycle_live_windows a_focus_report_fires_its_autocommand_once passes (ConPTY passes \e[I and \e[O on as focus events).
- [ ] ci / windows-latest: view-tui's every_way_out_stops_focus_reports_before_leaving_the_alternate_screen and taking_the_terminal_back_asks_for_focus_reports_again pass.
- [ ] ci / windows-latest: trust.rs's path_is_contained_errs_on_a_dangling_symlink is absent from the run, and the rest of view-ai passes.
- [ ] acceptance: a failing install step leaves the four legs skipped, and a deliberately failing leg uploads its evidence directory.
- [ ] Zoom matrix: a workflow_dispatch run finishes the full population inside 360 minutes with --test-threads=4, and no cell fails only because the host is starved.
- [ ] Zoom matrix: a run with AXES_ONLY set to one action narrows to it, and a misspelled AXES_ONLY fails naming the action.
- [ ] Release push order: push master, wait for the CI run on the release commit `anodizer tag --changelog` made to pass, then push the tag; ci-passed finds that run through `gh run list --commit` with only `actions: read`.
- [ ] Release: a tag pushed while its commit's CI is queued or in progress fails ci-passed with "CI for <sha> is still running", and re-running the failed jobs after CI passes builds the release.
- [ ] Release rehearsal: macos-latest is arm64 with Rosetta, `arch -x86_64 /usr/bin/true` succeeds, and the x86_64-apple-darwin bundle passes the engine, adapter and install checks.
- [ ] Release rehearsal: qemu-user-static registers /proc/sys/fs/binfmt_misc/qemu-aarch64 on ubuntu-latest, `qemu-aarch64-static -h` prints a default QEMU_LD_PREFIX line, the link to /usr/aarch64-linux-gnu is made there, and `env -i <bundle>/libexec/view/nvim --version` starts.
- [ ] Release rehearsal: the aarch64-unknown-linux-gnu bundle (pinned nvim-linux-arm64 included) passes every check under emulation, and its libraries line lists the engine's libraries through its own loader (it must not say "statically linked").
- [ ] Release rehearsal: publish downloads five checked-* markers and the "Require a checked bundle" step passes; it fails, naming the target, when one marker is missing.
- [ ] Release rehearsal: the Windows bundle still starts when only nvim.exe and the bin/*.dll and *.exe siblings are staged.
- [ ] Release rehearsal: the macOS archives hold no ._ entries.
- [ ] Release rehearsal from a branch whose name holds a slash: bundle paths are flat, and signing and verification pass.
- [ ] Release: each job finishes inside its bound (ci-passed 5, plan 10, adapter 30, bundle 120, publish 20).
