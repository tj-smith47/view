# Pending GHA verification

These are NOT bugs and NOT deferrable defects — they are verifications that
structurally need a GitHub Actions run to produce their evidence: a real
runner, published Actions, uploaded artifacts. Nothing local can stand in
for them, so they live here rather than in `known-bugs.md`, which tracks
findings that must be drained before work is called done.

One line per item, keyed to the run that proves it. A drained item is
deleted, with the run id going into the commit that deletes it; the history
of how a red run was fixed lives in the commit subjects.
- gh-macos `picker.minimal.first_page_p50_ms` back under its 4.5053 bar after the submit-hold fix (94ac8452..ab02753c): the next Bench run on master.
- gh-linux and gh-macos `reattach.user` `settled_ratio_p50`: the Bench gate legs report GATE COVERAGE FAIL until each cell is seated from its `bench-measured-<class>.toml` artifact (3ad41e7f): the next Bench run on master.
- S6 CI change (player worker commit): the Linux job installs libmpv2 + ffmpeg and sets VIEW_MEDIA_TEST_REQUIRE_LIBMPV=1; confirm the media_pane live tests RUN (not skip) on gh-linux and skip on macOS/Windows.

- The `advisories` job (cargo-audit install, `task advisories`) passes on the hosted runner: the next CI run on master.
- The Windows CI leg unpacks the engine zip and the shellcheck zip with the system tar (no unzip on the runner): the next CI run on master. The release workflow's Windows bundle does the same in `package-bundle.sh`: the first tag.

## From the CI and test change (78abbdbf), 2026-12-18

- [ ] ci / ubuntu-latest: `apt-get install kitty-terminfo` succeeds and `infocmp xterm-kitty` passes.
- [ ] ci / ubuntu-latest: `unshare -rm true` works, directly or after the apparmor sysctl, and terminfo_dirs_follow_the_engine ran and did not skip.
- [ ] ci / ubuntu-latest: `gh` and a Chrome binary are preinstalled (expected /usr/bin/google-chrome), and browser_pipe's a_real_chrome_draws_a_page_and_reports_its_title ran (no "skipped:" line), got a frame and the title view-real-chrome inside its bound.
- [ ] ci / ubuntu-latest: the pictures_through_tmux tests and clipboard_through_tmux ran under VIEW_TMUX_TEST_REQUIRE=1 with apt's tmux and did not skip; show-buffer held the line and the outer pty got the OSC 52 escape.
- [ ] ci / ubuntu-latest: `task lint:cross` passes as one command, including `cargo clippy --workspace --all-targets --all-features --target x86_64-pc-windows-gnu` (criterion's alloca and every dev-dependency under mingw).
- [ ] ci / all three legs: each finishes inside the 120-minute bound; mappings_live keys_typed_ahead_after_a_users_mapping_never_edit_the_buffer passes with the 4000 ms pause, and media_pane's Esc case passes on the Linux leg with libmpv.
- [ ] ci / windows-latest: lifecycle_live_windows a_focus_report_fires_its_autocommand_once passes (ConPTY passes \e[I and \e[O on as focus events).
- [ ] ci / windows-latest: view-tui's every_way_out_stops_focus_reports_before_leaving_the_alternate_screen and taking_the_terminal_back_asks_for_focus_reports_again pass.
- [ ] ci / windows-latest: trust.rs's path_is_contained_errs_on_a_dangling_symlink is absent from the run, and the rest of view-ai passes.
- [ ] advisories: `cargo install cargo-audit --locked --version 0.22.1` resolves and reads the current advisory database.
- [ ] acceptance: apt's `imagemagick` is ImageMagick 6 and installs `convert` and `import` (no `magick`), and image.sh takes `convert`.
- [ ] acceptance: apt's kitty ships `kitten`, and kitty starts under xvfb-run with Xvfb's GLX on llvmpipe and finds a monospace font.
- [ ] acceptance: supervision.sh, reattach.sh, media.sh and `image.sh kitty tmux` all pass with VIEW_ACCEPTANCE_REQUIRE=1 inside 45 minutes.
- [ ] acceptance: a failing install step leaves the four legs skipped, and a deliberately failing leg uploads its evidence directory.
- [ ] remote-ssh: installing openssh-server starts the distribution's sshd, and `systemctl disable --now ssh.socket ssh.service` succeeds on ubuntu-latest (both units exist there).
- [ ] remote-ssh: the job's sshd starts on 127.0.0.1:2222 with UsePAM yes and the internal-sftp subsystem, `ssh -o BatchMode=yes localhost true` succeeds, and remote-socket.sh's `scp -q` copies its fixtures.
- [ ] remote-ssh: remote_host --ignored and remote_real_ssh --ignored both pass against localhost with VIEW_REMOTE_TEST_HOST and VIEW_REMOTE_TEST_NVIM.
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
