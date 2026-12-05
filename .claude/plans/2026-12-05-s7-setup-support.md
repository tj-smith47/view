# S7 — Setup and support surface (2026-12-05)

Charter (`.claude/plans/2026-09-04-roadmap-restructure.md:250-254`): "T7 derived-defaults audit (#4), T13/T14 doctor (#2, #3), T16 adapter packaging (#5), T17 install from artifact on three platforms (#6), T25 ACP version honesty (#14)."

Every path and line below was read in the tree at `f9d47f10`. Nothing was built or run for this plan, so every count is a count by reading. The August task texts (`.claude/plans/2026-08-21-p6-polish.md` T7 :1329, T13 :1883, T14 :2054, T16 :2208, T17 :2291, T25 :2853) were written against thirteen config keys and a doctor in `view-native`. Both are stale. §0 says what stands.

## 0. Scope table

| Item | Exists today | Left | Evidence |
|---|---|---|---|
| T7 audit | **Mostly done.** The registry holds 117 keys by reading (no count is written in the tree). Precedence is flag, env, file, derived. Every key has a derived answer, `--clean` resolves all to derived, the registry and the example hold the same keys, both resolvers cover the registry, `VIEW_LOG` is never config. | One violation (`VIEW_MEDIA_AUDIO_OUTPUT`, §3). `docs/config.md` does not exist. No test walks the sources for `VIEW_*` reads. No test resolves the whole shipped example to its defaults. | `view-native/src/config/keys.rs:54-390`, `env_name` :406; `config/resolve.rs:277-290`, tests :1299, :1394, :1492, :1514, :1566, :1596; `keys.rs:469`; `crates/view/tests/config_registry.rs:10,36,73`; `view-core/src/config.rs:14-23` (`Source`) |
| T13 doctor, setup half | **No doctor code.** `--print-caps` prints the capability line and every registry row with its source, then exits before any spawn. `remote_guard.rs` says it is written to be absorbed by a doctor. README lists `view doctor` under Next. | Everything in §1 and §2. | `crates/view/src/main.rs:249, 895-950, 960-983, 1109`; `remote_guard.rs:14-18, 125-131`; `README.md:201-203`; spec :41, :264 (doctor lives in the bin) |
| T14 doctor, triage half | Nothing. No tmux check anywhere. `docs/multigrid.md:49-50` says the shipped doctor does not read its symptom list. | Fix hints, repro commands, tmux row, exit codes. | grep for `TMUX` in `view`, `view-tui`, `view-native` finds only `fkeys.rs:582,837` |
| T15 release pipeline (context) | **Done** (`24fceb8a`, `6408a2fa`). Config, workflow with keyless cosign sign and verify, bundle script, layout test. **No tag exists**, so no artifact has ever been produced. | Nothing in S7. | `.anodizer.yaml`; `.github/workflows/release.yml:76-102, 133-173`; `scripts/package-bundle.sh:114-116`; `crates/view/tests/release_layout.rs:62,130`; `git tag` prints nothing |
| T16 adapter packaging | Download, checksum, extract, then `npm ci` against a committed lockfile of 277 packages with per-OS entries. No bundled path, no source enum. | See §5 and ruling R1. The August claim that shipping the tarball makes first use work offline is **false**: the dependencies still come from the npm registry. | `view-ai/src/provision.rs:207-258, 308, 332, 349, 372, 411-423, 428-451, 572-600`; `view-ai/adapters/claude-code-0.81.2-package-lock.json` |
| T17 install from artifact | No install script, no harness binary. `task install` copies a source build. | A harness binary, runnable today against a locally staged bundle. The signature check needs a tagged release. | `Taskfile.yml:8-16`; `view-harness/Cargo.toml:8-18`; `package-bundle.sh:41-50` (`VIEW_ENGINE_PREFIX`) |
| T25 ACP version honesty | The refusal exists and one test pins that nothing is sent after it. **No test pins the message text. Nothing reports the agreed version.** `AiStatus::derive` has no production caller. `docs/ai.md` carries no dated protocol check. | The version carried outward, the doctor row, the text pin, the dated check. | `view-ai/src/acp/driver.rs:58, 349, 483-501, 1860-1876`; `view-core/src/native/ai_event.rs:37-40`; `view-core/src/native/ai_registry.rs:54-60, 96` |

Facts the units build on:

| # | Fact | Where |
|---|---|---|
| F1 | The CLI is one clap struct with a trailing passthrough. Every non-session mode is a flag (`--print-caps`, `--list`, `--kill`, `--print-clipboard`). There is no subcommand. | `main.rs:145-303` |
| F2 | Early exits before the spawn are pinned by a test that lists them (`print_caps_and_exit` is the eighth). Exit codes are pinned in `refusal.rs` `EXITS`. | `main.rs:2356-2416`; `refusal.rs:188` |
| F3 | Terminal facts: `TermCaps` (`tier`, `sync`, `truecolor`, `kitty_kbd`, `unicode_boxes`, `boxes_measured`, `kitty_graphics`, `picture_files`, `cell_px`), six `REGISTER` rows each with a `read` function and a fallback, `resolved()`, `CapsSource {Probed, Assumed, Override}`. | `view-core/src/model/caps.rs:11-41`; `view-tui/src/tiers.rs:205-218, 316-345, 1403-1432` |
| F4 | Features: six registry rows (`picker, tree, statusline, notifications, palette, tabline`) with `off_switch`. Eight exempt features carry their own off switch. Live takeovers: `report::report` and `Handover`. | `view-core/src/native/registry.rs:14-46, 48-78`; `native/mappings.rs:870`; `view-native/src/report.rs:51, 128`; `supersede.rs:28, 263` |
| F5 | Engine: `BundledEngine::resolve` reads `<prefix>/libexec/view/nvim` and its runtime. `engine_config` picks named binary, then bundled, then PATH. `.engine-pin` is `v0.12.4` and is **not** compiled into the binary. `ApiInfo` carries major and minor, no patch. `on_path::locate` finds a program. | `view-engine/src/process.rs:84-128, 996-1003`; `main.rs:500-542, 558-571, 1246`; `on_path.rs:25, 54` |
| F6 | `--clean` skips the file and the environment layer. `--appname` sets `NVIM_APPNAME`. With `--remote`, `--nvim-bin` names the far editor. | `main.rs:706-734, 160-168, 505-513` |
| F7 | Notification history: `record_history_only` writes an entry that never toasts. `toggle_notifications_stream` opens the history. | `view-core/src/model.rs:1795-1798`; `update/surfaces.rs:1164-1176` |
| F8 | `:View <feature> <verb>` is a chain of string matches. Forms no key reaches live in `COMMAND_ONLY_FORMS` (23 rows) and tests hold the usage line to them. A request the bin must answer rides a `Model` flag (`key_profile_report_requested`), which `NativeSession` reads. | `update/invoke.rs:15-239, 262-268`; `native/mappings.rs:423-520, 1106-1182`; `crates/view/src/native.rs:816-819, 3171-3201` |
| F9 | Browser: `detect(configured, path_var, roots, euid_is_root) -> Detection {Found, Absent, Refused}` and `notice(&Detection)`. The tile's only call is in `browser.rs`. | `view-native/src/browser/detect.rs:62-108, 259-290`; `crates/view/src/browser.rs:190-210` |
| F10 | Media: `media::pane::installed()` (libmpv on disk), `host_audio_outputs` with the PipeWire socket check, `AUDIO_OUTPUT_VAR`, player lookup through `on_path::resolve_program`. The model holds `media_pane_available`. | `crates/view/src/media/pane.rs:69-115, 122, 205-216`; `media.rs:298`; `main.rs:1309` |
| F11 | Remote: `Reachability`, `probe_connection`, `client_lookup`, `deny_absent_ssh`. A non-login ssh shell on macOS has no `/opt/homebrew/bin`, so `--nvim-bin` is needed there. | `remote_guard.rs:115, 125-135, 166, 399-430`; `.claude/HANDOFF.md:3590` |
| F12 | AI config: `AiConfig::resolve`, `rows()`, `notices()`, `env_names()`, five keys. The agent is refused in a remote session. | `view-ai/src/config.rs:80, 238, 326, 334, 359`; `update/invoke.rs:67-78` |
| F13 | `view` is a bin-only crate, so its unit tests run as `cargo test -p view --bin view <filter>` and its integration tests cannot import its modules. | `crates/view/Cargo.toml:8-10` |
| F14 | File-size gate: 1000 production lines. `view-native/src/config.rs` 993, `view-core/src/msg.rs` 992, `runtime.rs` 981, `process.rs` 976. | `scripts/audit-god-files.sh --counts` |

## 1. Decisions taken in this plan

1. **`view doctor` is a first-token word, and it stays a word.** The README and spec :41 already promise that spelling. `main` removes `doctor` when it is `argv[1]`, then parses the rest with the existing `Cli`, so every flag works after it. `view ./doctor` opens a file of that name.
   ```
   view doctor
   view doctor config
   view doctor --remote mbp --nvim-bin /opt/homebrew/bin/nvim
   ```
2. **One optional word narrows to a section.** `config`, `engine`, `terminal`, `features`, `ai`, `media`, `browser`, `remote`. The only section that prints more when named is `config`: the full report lists the keys you set and counts the rest, `view doctor config` lists every key. A word that names no section is refused with the list.
3. **No `--json`.** No mode of this CLI prints JSON (F1), the install harness reads the exit code, and no consumer exists. The report is plain data, so a second renderer is small when one is asked for.
4. **`--print-caps` stays.** Its tests and the keymaps docs test depend on it (`config.rs:2844`). The doctor's config rows come from the same `held_rows` call (`claims.rs:133`), so the two cannot disagree.
5. **The doctor lives in the `view` bin** (new `crates/view/src/doctor.rs` and `crates/view/src/doctor/`). This replaces August decision 4. The bin is the only crate allowed to name `view-tui`, `view-native`, `view-ai` and `view-engine` together, the media and remote checks already live there (F10, F11), and the spec puts doctor there (:264). No lib crate gains a doctor type.
6. **Three layers, one direction.** `Facts` (new, plain data) is filled two ways: `facts::standalone` by asking the machine, `facts::live` from the running session. `rows::report(&Facts) -> Report` is pure. `render::text(&Report) -> String` is pure. Two fills, one report, one renderer.
7. **Observed and predicted are in the type.** `Row { label, value, hint: Option<String>, verdict, seen }` with `Seen::{Observed, Predicted}` and `Verdict::{Ok, Note, Warn, Problem}`. The renderer prints `predicted` at the end of a predicted row. Standalone predicts: the layout mode, what each feature will take over, the agent session. Everything asked of the machine (terminal answers, engine handshake, files on disk) is observed in both fills.
8. **Exit codes.** `0` for ok, note and warn. `1` when any row is a problem. A supported override is never a problem: a named `nvim_bin` of another version is a note.
   ```
   $ view --nvim-bin /nope doctor; echo $?      # opens ./doctor, flags come after the word
   $ view doctor --nvim-bin /nope; echo $?
   1
   ```
9. **The standalone engine row is a real handshake.** It spawns the engine `engine_config` builds for this invocation, reads `nvim_get_api_info`, and shuts it down without attaching a UI. `ApiInfo` gains `version_patch`. The pin is compiled in with `include_str!` of `.engine-pin`.
10. **In-session form: `:View doctor`** (completion form `doctor open`). The core sets a `Model` flag (F8). The bin fills `Facts` from the session, renders, and opens the text in a read-only scratch buffer in a tab of its own through `Effect::Rpc` (`RpcCall::ShowReport`), where the person can yank, search and scroll it. No new overlay, no new `Msg` or `Effect` variant. Amended 2026-12-05: the history draws one row per entry, so the first build wrote about 60 entries per run, pushed real notifications out of the 200-entry ring, and copied one line per `y`.
    ```
    :View doctor
    ```
11. **Every detection goes through the tile's own function.** Browser: the block at `browser.rs:190-204` is extracted to one function both callers use. libmpv: `media::pane::installed()`. Sound: `host_audio_outputs`. Player: `on_path::resolve_program`. Terminal: `tiers::register()` rows. Remote: `remote_guard`. §4 names the tests.
12. **Every fix hint is a line a person can paste or a key they can write.** §2 gives the wording per row.
13. **`[media] audio_output` becomes a registry key** (§3). The environment name does not change.
14. **T16 builds the part that is true under every ruling** (§5): a bundled, checksum-verified tarball is preferred, and the doctor says where the adapter came from and that its dependencies install on first use.

## 2. The report

### 2.1 Rows per section

| Section | Row | Source (existing unless marked new) | Verdict and hint |
|---|---|---|---|
| Config | file path, present or absent | `resolve_config_path` `main.rs:706`, `load_view_config` | unreadable or unparseable: problem, hint is the parser's own line and column |
| | each key a flag, variable or file set | `held_rows` `claims.rs:133`, `AiConfig::rows` `config.rs:334` | ok |
| | `keys.desktop_modifier` | `modifier_for` `main.rs:916-919` | ok |
| | notices | `ResolvedConfig::notices` `answer.rs:46`, `AiConfig::notices` | warn, the notice text |
| | count of keys at their defaults | registry length minus the above | ok, hint `view doctor config lists every key` |
| | other variables set: `VIEW_LOG`, `VIEW_REDRAW_LOG` | new table `OTHER_VARIABLES` in `doctor/facts.rs` | note |
| Engine | which editor runs and why (bundled, named by which layer, PATH) | `engine_config` `main.rs:500`, `BundledEngine::resolve`, `on_path::locate` | none found: problem, hint is `spawn_failure_context`'s sentence (`main.rs:558-571`) |
| | its version against the pin | handshake `ApiInfo` plus new `version_patch` | PATH engine differs: warn. Named engine differs: note |
| | `nvim` on PATH when it is not the one used | `on_path::locate` | note |
| | profile (`NVIM_APPNAME`) and source | `ResolvedEngine.appname` | ok |
| | layout mode | `resolved.engine.single_grid`; live: the attach | predicted standalone |
| Terminal | level and where it came from | `caps.tier`, `caps_source_label` `main.rs:996` | `Assumed`: warn, hint `--tier` |
| | one row per `REGISTER` entry, with the fallback variable when the terminal gave no answer | `tiers::register()` `tiers.rs:328` | ok |
| | pictures and video: pixels or half blocks | `kitty_graphics`, `picture_files` through the register's `read` | half blocks: note |
| | cell size | `caps.cell_px` | ok |
| | tmux, only when `$TMUX` is set | new: one bounded `tmux display-message` and `list-clients` read of `set-clipboard` and each client's features | `external` or `off`: warn, hint `tmux set -s set-clipboard on`. Amended 2026-12-05: the `allow-passthrough` row was untrue, since view wraps nothing for tmux passthrough; pictures inside tmux draw as half blocks until graphics are wrapped for it, which is its own feature on the task list. |
| Features | each registry feature: on or off, source, off switch | `registry::features()`, `resolved.tables.native` | ok |
| | what each took over | live: `report::report` handovers. Standalone: `supersede::plan` | predicted standalone |
| AI | enabled, agent | `AiConfig` | off: note |
| | adapter version, ready or not, where it came from | `pinned_version`, `adapter_is_ready` (never provisions), new `AdapterSource` | not ready: note, hint `the first :View ai open downloads it` |
| | `node`, `npm` | new read-only `provision::runtime_presence` beside `resolve_node` :372 | absent with the pinned agent: problem, hint is `ProvisionError::NodeNotFound`'s remedy |
| | protocol view speaks, protocol agreed | `PROTOCOL_VERSION` made `pub`; live: `AiStatus` | agreed is live only |
| | session state, pending edits | `AiStatus::derive` `ai_registry.rs:96` | live only |
| Media | `[media] enabled`, `mode` | resolver | ok |
| | player on PATH | `resolve_program` as `media.rs:298` | absent: warn, hint `install mpv or set [media] player` |
| | libmpv | `media::pane::installed()`; live: `model.media_pane_available` | absent: note, `videos take the whole screen` |
| | sound outputs | `host_audio_outputs(&[])` `pane.rs:78` | PipeWire left out: note, hint `[media] audio_output` |
| Browser | found path, packaging | extracted `browser::detection()` (new name for `browser.rs:190-204`) | value and hint are `detect::notice`'s own text. Absent: warn. Refused: warn. Snap or Flatpak: note |
| | profile | `[browser] profile` | ok |
| Remote | ssh client | `client_lookup` `remote_guard.rs:115` | absent: note without `--remote`, problem with it |
| | with `--remote`: connection | `probe_connection` :399 | rejected: problem, hint `ssh -o BatchMode=yes <host>` |
| | with `--remote`: far editor and version | new `probe_remote_editor`, the same connection running `<nvim_bin> --version` | not found: problem, hint `--nvim-bin /opt/homebrew/bin/nvim` on macOS, with the sentence that a non-login shell does not read your shell profile |
| | live in a remote session: host, and that the agent is off | `model.remote` | observed |
| Try | `view --clean`; the bare editor command with the resolved binary and profile; `view --single-grid` with a link to `docs/multigrid.md` | resolved values | always printed, no verdict |

### 2.2 Design sample (to be replaced in review by real rendered output)

A Linux machine: release bundle under `~/.local/view`, kitty inside tmux with passthrough off, a snap Chromium, mpv without libmpv, node present, adapter never fetched.

```
view 0.1.0 doctor

Config
  ok    file                  ~/.config/view/view.toml
  ok    ui.panes              tiles                           config file
  ok    native.tree           false                           VIEW_NATIVE_TREE
  ok    keys.desktop_modifier super                           derived
  ok    115 other keys are at their defaults
        view doctor config lists every key

Engine
  ok    editor                ~/.local/view/libexec/view/nvim (bundled)
  ok    version               v0.12.4, the version this release was tested with
  note  nvim on PATH          /usr/bin/nvim, not used
  ok    profile               nvim (NVIM_APPNAME is unset)
  ok    layout                multigrid                       predicted

Terminal
  ok    level                 standard (probed)
  ok    sync                  true
  ok    truecolor             true
  ok    kitty_kbd             false
  ok    unicode_boxes         true
  ok    kitty_graphics        false
  ok    picture_files         false
  note  pictures and video    half blocks
  warn  tmux                  set-clipboard is external
        tmux set -s set-clipboard on

Features
  ok    picker                on                              predicted
  ok    tree                  off (VIEW_NATIVE_TREE)          predicted
  ok    statusline            on                              predicted
  ok    notifications         on                              predicted
  ok    palette               on                              predicted
  ok    tabline               on (follows ui.panes)           predicted
        a feature goes back to your plugins with its key under [native], e.g. native.picker = false

AI
  ok    agent                 claude-code 0.81.2
  note  adapter               not on this machine yet
        the first :View ai open downloads it and installs its packages with npm
  ok    node                  /usr/bin/node
  ok    npm                   /usr/bin/npm
  ok    protocol              ACP version 1

Media
  ok    player                /usr/bin/mpv
  note  libmpv                not found: videos take the whole screen
  note  sound                 pulse,alsa,oss,jack,sndio,sdl,openal (no PipeWire server answered)
        [media] audio_output names the outputs to try

Browser
  note  browser               /snap/bin/chromium is a snap package
        if the browser tile stays blank, set [browser] binary to a Chromium installed outside snap

Remote
  ok    ssh                   /usr/bin/ssh

Try
  view --clean                                  view without your config
  ~/.local/view/libexec/view/nvim               your config without view
  view --single-grid                            if a window is drawn in the wrong place (docs/multigrid.md)

1 warning, 0 problems
```

## 3. Derived-defaults audit (T7), re-scoped

Rule: a key the tool can work out is optional, and its absent answer is the worked-out one. Precedence for every row: flag, then `VIEW_<TABLE>_<KEY>` (`keys.rs:406`), then file, then derived. **No key is required today** (`resolve.rs:1394`, `:1566`).

| Table | Keys | Flag | Default | Derived from |
|---|---|---|---|---|
| `ui` | `tier` | `--tier` | `auto` | the terminal's answers |
| | `theme` | `--theme` | `auto` | the colorscheme your config ends on |
| | `panes` | `--panes` | computed | tiling and ssh markers in the environment (`keys.rs:71-81`) |
| | `gaps`, `fit_active` | none | `true`, `false` | fixed |
| | `pill_caps`, `tree_icons` | none | `auto` | terminal and font answers |
| | `tile_titles` | none | `{}` | fixed |
| `ui.tokens` | `accent` | none | `auto` | the colorscheme |
| `ui.surfaces.<s>` ×7 | `placement`, `anchor`, `size` (21) | none | per surface | `SurfaceLayout::default_for` (`keys.rs:127-148`) |
| `ui.surfaces.tree` | `hover_preview_ms`, `hover_preview_size` | none | constants | `config/tree_hover.rs:176-184` |
| `engine` | `nvim_bin` | `--nvim-bin` | `bundled` | the layout beside the executable, else PATH |
| | `appname` | `--appname` | computed | `NVIM_APPNAME` in the environment |
| | `single_grid`, `detachable` | `--single-grid`, `--detachable` | `false` | fixed |
| `native` | `picker`, `tree`, `statusline`, `notifications`, `palette` | none | `true` | the feature registry's `default_on` |
| | `tabline` | none | computed | follows `ui.panes` (`keys.rs:195-199`) |
| | `tree_width`, `tabline_shows` | none | `30`, `tabs` | fixed |
| `keys` | `sidebar_wider`, `sidebar_narrower`, `composer_newline`, `resize_mode`, `toggle_gaps`, `cycle_surfaces`, `key_log`, `dvr_scrub` | none | `keys.rs:218-260` | fixed |
| | `profile`, `desktop_modifier` | none | computed | environment markers; the keyboard answer |
| `keys.desktop` | 47 chords | none | computed | the resolved modifier (`keys.rs:277-289`) |
| `supervision` | `auto_restart` | none | `true` | fixed |
| `dvr` | `enabled`, `max_mb` | none | `false`, `64` | fixed |
| `media` | `enabled`, `player`, `mode` | none | `true`, `mpv`, `auto` | `mode` from libmpv and the terminal |
| `image` | `enabled` | none | `true` | fixed |
| `browser` | `enabled`, `binary`, `profile`, `home` | none | `true`, computed, `ephemeral`, `about:blank` | `binary` from the PATH and bundle search |
| `ai` | `enabled`, `agent`, `panel_width`, `fleet` | none | `true`, `claude-code`, `30`, `true` | fixed |
| `ai.review` | `open_target` | none | `current` | fixed |

`VIEW_*` names the shipped binary reads that the registry does not generate:

| Variable | Read at | Kind | Verdict |
|---|---|---|---|
| `VIEW_LOG` | `crates/view/src/vlog.rs:49` | diagnostics, optional, off when unset | fine; listed by the doctor |
| `VIEW_REDRAW_LOG` | `view-engine/src/redraw_log.rs:114` | diagnostics, optional | fine; listed by the doctor |
| `VIEW_REMOTE_ROOT` | `view-engine/src/process.rs:1823` | set by view for its own child | internal; listed as internal |
| `VIEW_BENCH_TAP_FD`, `VIEW_LIVE_STUB_FPS` | `view-engine/src/tap.rs:43`, `view-tui/src/tap.rs:135`, `media/pane/stub.rs:24` | `bench-taps` builds only | internal |
| **`VIEW_MEDIA_AUDIO_OUTPUT`** | `media/pane.rs:69`, read at :102 | a setting | **Violation.** It is spelled like `[media] audio_output`, yet no such key exists. It has no file layer, no source row, no example entry, and `--clean` does not suppress it. It breaks `keys.rs:402-404` ("a resolver claims exactly the names this function generates and reads no other"). |

Fix (Unit 1): `media.audio_output` joins the registry with default `auto`, meaning today's rule (the player's own order, with PipeWire left out when no PipeWire server answers). `audio_outputs` takes the resolved value where it reads the variable today.

Still owed for T7 after that: `docs/config.md` (Unit 2), the whole-example test (Unit 2), the source walk (Unit 5).

## 4. Class rules held by test

| Rule | Test (new) | Where |
|---|---|---|
| Every registry key appears in `view doctor config` | `the_config_section_lists_every_registry_key` | `crates/view/src/doctor/rows.rs` |
| Every key a layer set appears in the short report | `a_key_any_layer_set_is_never_folded_into_the_count` | same |
| Every `VIEW_*` literal in production sources is a registry name or an `OTHER_VARIABLES` row, and no row is unused | `every_view_variable_the_binary_reads_is_a_registry_name_or_a_listed_one` | `crates/view/src/doctor/facts.rs`, walking `crates/*/src` through `view_test_support::rust_source::without_test_modules` (`rust_source.rs:271`) |
| The pure layers ask the machine nothing | `the_report_and_the_renderer_read_no_process_state` (no `std::env`, `std::fs`, `std::process`, `Command` in `doctor/rows.rs` or `doctor/render.rs`) | `crates/view/src/doctor/render.rs` |
| Each detection has one asking function, used by the tile and the doctor | `every_detection_the_doctor_reports_is_the_tiles_own_function`: a `DETECTIONS` table of function names; each is named in `doctor/facts.rs` and at its tile site, and `detect::detect(` appears in one production file | `crates/view/src/doctor/facts.rs` |
| Every capability bit is a terminal row | `the_terminal_section_has_a_row_for_every_register_entry` | `doctor/rows.rs` |
| Every feature is a features row with its off switch | `the_features_section_names_every_feature_and_its_off_switch` | `doctor/rows.rs` |
| Standalone never claims to have seen a session | `a_standalone_report_marks_what_a_session_would_decide_as_predicted` | `doctor/rows.rs` |
| The exit follows the worst row | `the_exit_status_is_one_only_when_a_row_is_a_problem` | `crates/view/src/doctor.rs` |
| `docs/config.md` lists every key | `the_config_page_lists_every_registry_key_with_its_default` | `view-native/src/config/keys.rs` tests |
| `docs/doctor.md` names every section | `the_doctor_page_names_every_section` | `crates/view/src/doctor.rs` |

## 5. T16, T17, T25: what is provable where

| Item | Built and proven on this host now | Needs another host | Needs a tagged release |
|---|---|---|---|
| T16 | bundled tarball preferred and checksum-verified, source enum, doctor row, the bundle script staging a tarball from disk, layout test extended | none | the tarball inside a published archive; its signature |
| T17 | the harness binary, run against a bundle staged with `package-bundle.sh stage` and `archive` from a local release build, with the signature step reported as skipped | `ssh mbp`, `ssh winserver` runs of the same binary on bundles built there | `cosign verify-blob` on a published archive |
| T25 | all of it (driver tests, the status field, the row) | none | none |

Order: T25 rides the AI unit (6). T16 (9) and T17 (10) come last and depend only on local staging. Nothing waits on a push.

T25 code today: `driver.rs:58` (`const PROTOCOL_VERSION: i64 = 1`), sent at :349, compared at :489-490, refusal text at :496-498, `return` at :500, test `a_version_mismatch_never_reaches_session_new` :1860-1876.

## 6. Units, in build order

Every unit: one implementer in an export under `~/.cache`, the focused checks only, one review from the diff and those checks, then one `nice -n 15 task commit PATHS="…" -- -m "…"` on the main tree. No worktrees. Before each unit run `bash scripts/audit-god-files.sh --counts` (F14). A signature another crate calls is added beside the old one.

### Unit 1: `[media] audio_output` is a config key (T7)

- Failing tests:
  - `audio_output_reads_flagless_through_env_then_file` in `view-native/src/config/media.rs`
  - `an_absent_audio_output_leaves_the_pipewire_rule_in_charge` and `a_named_audio_output_is_tried_as_written` in `crates/view/src/media/pane.rs` (the two existing cases around :92-115 move to the new parameter)
  - existing `the_registry_and_the_example_document_the_same_keys` goes red until the example carries the key
- Files: `view-native/src/config/media.rs`, `config/keys.rs` (row after `media.mode`, :321), `config/resolve/answer.rs`, `view.toml.example` (`[media]`, :185), `crates/view/src/media/pane.rs` (`audio_outputs` takes `Option<&str>`; `AUDIO_OUTPUT_VAR` and the `var` read at :102 go), its caller, `docs/keymaps.md:229`.
- Checks: `cargo test -p view-native --lib config::`, `cargo test -p view --bin view media::pane`.
- Commit: `feat(media): the sound outputs the player tries can be set in view.toml`
- Not verified here: sound on a real device (no sound device on this host); macOS (`ssh mbp`); Windows.

### Unit 2: the config page and the example that resolves to its defaults (T7)

- Failing tests, in `view-native/src/config/keys.rs` tests:
  - `the_config_page_lists_every_registry_key_with_its_default`
  - `the_shipped_example_resolves_to_every_derived_default` (parse `view.toml.example`, resolve with no environment, compare each row's value to the row from `ViewConfig::defaults()`)
- Files: `docs/config.md` (new: one table per `[table]`, columns key, flag, variable, default, what absent means; rows written from §3), `view.toml.example` only if the second test finds a value that differs.
- Check: `cargo test -p view-native --lib config::keys`.
- Commit: `docs(config): every key, its flag, its variable and its default on one page`
- Not verified here: nothing host-bound.

### Unit 3: the report model and its text

- Failing tests in `crates/view/src/doctor.rs` and `doctor/render.rs` (new):
  - `the_exit_status_is_one_only_when_a_row_is_a_problem`
  - `a_predicted_row_says_so_and_an_observed_one_does_not`
  - `a_hint_is_printed_under_its_row`
  - `the_last_line_counts_warnings_and_problems`
  - `the_report_and_the_renderer_read_no_process_state`
- Files (all new): `crates/view/src/doctor.rs` (`Verdict`, `Seen`, `Row`, `Section`, `Report`, `Report::worst`, `exit_code`), `crates/view/src/doctor/render.rs` (`text(&Report) -> String`, plain ASCII marks `ok note warn PROBLEM`), `mod doctor;` in `main.rs`.
- Check: `cargo test -p view --bin view doctor::`.
- Commit: `refactor(doctor): the report a doctor prints, as rows with a verdict and a fix`
- Not verified here: nothing host-bound.

### Unit 4: `view doctor` reports config, engine, terminal and features

- Failing tests:
  - `crates/view/src/main.rs` tests: `doctor_is_a_command_only_as_the_first_word` (`view a.txt doctor` and `view ./doctor` open files), `flags_after_the_word_doctor_are_views_own`, `a_word_after_doctor_that_names_no_section_is_refused_with_the_list`; the early-exit pin at `main.rs:2356-2416` gains the doctor's exit
  - `crates/view/src/doctor/rows.rs` (new): the four class tests of §4 for config, terminal and features, plus `a_path_engine_of_another_version_is_a_warning`, `a_named_engine_of_another_version_is_a_note`, `no_engine_anywhere_is_a_problem_naming_the_layer_that_chose_it`, `an_unparseable_config_file_is_a_problem_with_its_line`
  - `view-engine/src/process.rs` tests: `the_handshake_reads_the_patch_version`
  - `crates/view/tests/cli_live.rs`: `view_doctor_prints_every_section_and_exits_zero_on_a_working_setup`, `view_doctor_exits_one_when_the_named_editor_is_missing`, `view_doctor_never_runs_the_users_config` (an init that writes a marker file; the marker is absent after the run)
- Files: `main.rs` (strip the word ahead of `Cli::parse`, `main.rs:1087`; call beside `print_caps_and_exit`, :1109; the row builder inside `caps_notice` :920-937 becomes a function both callers use), `doctor/facts.rs` (new; `Facts`, `facts::standalone`, `ENGINE_PIN` from `.engine-pin`), `doctor/rows.rs`, `view-engine/src/process.rs` (`ApiInfo.version_patch`, added to the struct and to the handshake decode), `refusal.rs` `EXITS` :188, `docs/doctor.md` (new), `README.md` (§7), `docs/multigrid.md:49-50`, `scripts/check-engine-pin.sh` if the gate flags the `include_str!`.
- Checks: `cargo test -p view --bin view doctor::`, `cargo test -p view --test cli_live doctor`, `cargo test -p view-engine --lib process::tests::the_handshake`.
- Latency: nothing on the key, grid or paint paths. One `argv[1]` compare before `Cli::parse`. The handshake engine is spawned only by `view doctor`.
- Commit: `feat(doctor): view doctor says which editor, config and terminal view found, and what to fix`
- Not verified here: whether the pinned engine sources a config before a UI attaches (the marker test is the check); macOS and Windows (`ssh mbp`, `ssh winserver`), where `CapsSource::Assumed` is the Windows answer; CI.

### Unit 5: media, browser, tmux and the variable list

- Failing tests:
  - `doctor/rows.rs`: `a_missing_player_is_a_warning_with_the_install_line`, `absent_libmpv_is_a_note_that_videos_take_the_whole_screen`, `the_browser_row_is_the_tiles_own_notice_text`, `no_tmux_row_outside_tmux`, `tmux_with_passthrough_off_is_a_warning_with_the_command_that_turns_it_on`
  - `doctor/facts.rs`: `every_view_variable_the_binary_reads_is_a_registry_name_or_a_listed_one`, `every_detection_the_doctor_reports_is_the_tiles_own_function`
  - `crates/view/src/browser.rs` tests: `the_tile_and_the_doctor_ask_for_the_browser_the_same_way`
- Files: `crates/view/src/browser.rs` (the block at :190-204 becomes `pub(crate) fn detection() -> Detection`), `doctor/facts.rs` (`OTHER_VARIABLES`, `DETECTIONS`, the tmux read with a bounded wait per `.claude/rules/rust.md`), `doctor/rows.rs`, `scripts/check-style.sh` (`TIED_SPAWN_SITES` :617 row for tmux), `scripts/test-fixtures/fake-tmux` (new committed fixture; a test never writes the program it runs), `docs/doctor.md`.
- Checks: `cargo test -p view --bin view doctor::`, `cargo test -p view --bin view browser::`, `bash scripts/check-style-cases.sh`.
- Commit: `feat(doctor): view doctor covers the player, the browser and tmux`
- Not verified here: a real tmux with passthrough on and off, in a graphics terminal (none on this host); macOS app-bundle browsers (`ssh mbp`); Windows.

### Unit 6: the agent rows and the agreed protocol version (T25)

- Failing tests:
  - `view-ai/src/acp/driver.rs`: `session_ready_carries_the_agreed_protocol_version`; regression pins that pass on first run and say so in their doc comments: `the_version_refusal_names_both_versions`, `an_answer_with_no_version_is_refused_in_words`
  - `view-core/src/native/ai_registry.rs`: `the_status_reports_the_agreed_protocol_version_once_a_session_is_ready`
  - `view-ai/src/provision.rs`: `runtime_presence_finds_node_and_npm_and_installs_nothing`
  - `doctor/rows.rs`: `an_adapter_not_yet_fetched_is_a_note_and_is_not_fetched`, `a_missing_node_is_a_problem_for_the_pinned_agent`, `a_custom_agent_command_needs_no_node`
- Files: `view-ai/src/acp/driver.rs` (`pub const PROTOCOL_VERSION`; `SessionReady` gains `protocol_version: i64`), `view-core/src/native/ai_event.rs:37`, the panel state field and its fold in `view-core/src/update/ai.rs`, `ai_registry.rs` (`AiStatus.protocol_version: Option<i64>`), `view-ai/src/provision.rs` (`pub fn runtime_presence()`), `doctor/facts.rs`, `doctor/rows.rs`, `docs/ai.md` (a dated "Protocol version" paragraph with its sources), `docs/doctor.md`.
- Mutation the reviewer runs: relax `driver.rs:490` to accept any version; both pins and the existing :1860 test must go red.
- Checks: `cargo test -p view-ai --lib acp::driver`, `cargo test -p view-core --lib native::ai_registry`, `cargo test -p view --bin view doctor::`.
- Latency: none. The version rides an event already sent once per session.
- Commit: `feat(ai): view says which ACP version it agreed with the agent`
- Not verified here: a real agent session (needs credentials; `task acceptance:acp` is the leg); the protocol's current state must be read from its own site on the day and dated. If version 2 has left draft, the implementer writes a five-line pitch for the user and implements nothing.

### Unit 7: `:View doctor` inside a session

- Failing tests:
  - `view-core/src/native/mappings.rs`: `view_doctor_is_a_form_without_a_key`; the usage tests :1106-1147 go red until the form exists
  - `view-core/src/update/invoke/tests.rs`: `view_doctor_asks_for_the_report_and_opens_the_history`, `a_bare_view_doctor_is_the_same_request`
  - `view-surface/src/cache.rs`: existing `every_model_field_is_a_paint_input_or_named_here` goes red until the new field is classified beside `key_profile_report_requested` (:85)
  - `crates/view/src/native.rs`: `a_requested_report_is_written_to_the_history_once_and_never_toasted`
  - `doctor/rows.rs`: `the_live_report_marks_takeovers_and_the_session_as_observed`, `a_remote_session_reports_its_host_and_that_the_agent_is_off`
- Files: `view-core/src/model.rs` (`doctor_requested: bool`), `update/invoke.rs` (one arm before :227), `native/mappings.rs` (`COMMAND_ONLY_FORMS` row 24: `doctor open`), `view-surface/src/cache.rs` classification, `crates/view/src/native.rs` (read the flag as :816-819 does), `doctor/facts.rs` (`facts::live`), `docs/keymaps.md` (table at :1265-1276), `docs/cheatsheet.md` (:437 area), `docs/doctor.md`.
- Checks: `cargo test -p view-core --lib native::mappings`, `cargo test -p view-core --lib update::invoke`, `cargo test -p view-surface --lib cache`, `cargo test -p view --bin view native::`.
- Latency: one string compare in `feature_invoke`, reached only by a typed `:View` line. No key-dispatch, grid or paint code changes. The history overlay is the existing one and the frame cache already compares the history it shows.
- Commit: `feat(doctor): :View doctor shows the report for the session you are in`
- Not verified here: how a 60-line entry reads in the history at a small terminal (capture in §8); Windows.

### Unit 8: `view doctor --remote <host>`

- Failing tests:
  - `crates/view/src/remote_guard.rs`: `the_far_editor_probe_reports_its_version`, `a_far_editor_that_is_not_found_is_told_apart_from_a_refused_connection` (fixtures from the `scripts/test-fixtures/fake-ssh*` family; a new `fake-ssh-no-nvim` if none exits 127)
  - `doctor/rows.rs`: `a_far_editor_not_found_names_nvim_bin_and_the_shell_profile_gap`, `without_remote_a_missing_ssh_client_is_a_note`, `with_remote_a_missing_ssh_client_is_a_problem`
- Files: `remote_guard.rs` (`probe_capturing` :430 gains the command as a parameter beside the existing callers; new `probe_remote_editor`), `doctor/facts.rs`, `doctor/rows.rs`, `docs/doctor.md`, `docs/sessions.md` (one paragraph: check a host before a session).
- Checks: `cargo test -p view --bin view remote_guard`, `cargo test -p view --bin view doctor::`.
- Commit: `feat(doctor): view doctor --remote checks the connection and the editor on the other machine`
- Not verified here: a real sshd. Run `view doctor --remote mbp` with and without `--nvim-bin /opt/homebrew/bin/nvim` from this host for §8; Windows as the near side.

### Unit 9: the adapter that ships with the release (T16)

- Failing tests in `view-ai/src/provision.rs`:
  - `a_bundled_tarball_is_used_without_a_download`
  - `a_corrupt_bundled_tarball_is_refused_and_named` (no fall-through to a download)
  - `with_no_bundle_the_cache_then_the_download_answer_as_before`
  - `the_source_says_where_the_adapter_came_from`
  - in `crates/view/tests/release_layout.rs`: `the_bundle_carries_the_adapter_where_the_binary_looks_for_it`
- Files: `view-ai/src/provision.rs` (`AdapterSource {Bundled, Cache, Downloaded}`; `ensure_adapter_from(id, bundled_root: Option<&Path>) -> Result<(PathBuf, AdapterSource), ProvisionError>` beside `ensure_adapter`, which stays until its last caller moves), the caller in `crates/view/src/ai_worker.rs` (passes `<prefix>/libexec/view/adapters`, resolved beside `BundledEngine`), `scripts/package-bundle.sh` (`stage` copies a tarball named by `VIEW_ADAPTER_TARBALL` into `libexec/view/adapters/`), `.github/workflows/release.yml` (one job fetches the tarball once through the same Rust code and shares it as an artifact; the script carries no URL or checksum), `doctor/rows.rs`, `docs/ai.md`, `scripts/audit-deps.sh` untouched.
- Checks: `cargo test -p view-ai --lib provision`, `cargo test -p view --test release_layout`, `bash scripts/check-engine-pin-cases.sh`.
- Commit: `feat(ai): a release carries its pinned agent adapter, checked the same way as a download`
- Not verified here: the release workflow job (CI, on a tag); first use with no network still needs the npm registry for the adapter's packages until R1 is ruled; Windows `npm.cmd`.

### Unit 10: install from the artifact (T17)

- Failing tests in `view-harness` (new `src/install.rs`): `a_bundle_without_its_engine_fails_at_the_doctor_step_by_name`, `a_decoy_nvim_ahead_on_path_is_not_the_engine_the_bundle_runs`, `a_skipped_signature_is_printed_as_skipped`.
- Files: `crates/view-harness/src/bin/install_artifact.rs` (new, opening with `view_proc::prepare_to_tie_children()`), `crates/view-harness/src/install.rs` (new), `crates/view-harness/Cargo.toml` (`[[bin]] install-artifact`), `Taskfile.yml` (`acceptance:install`), `README.md` install section only if a step changes.
- What it does, one summary line per step: (1) `cosign verify-blob`, or `signature: skipped (local bundle)` under `--unsigned`; (2) unpack into an empty prefix with a scrubbed environment; (3) `view --version`, then `view doctor` exits 0 and its engine row names the bundled path and the pin; (4) a decoy `nvim` first on PATH changes nothing; (5) open, type, save and quit through a pty (`portable-pty`, ConPTY on Windows) and compare the file; (6) the adapter row says `Bundled`.
- Checks: `cargo test -p view-harness --lib install`; then one real run: `cargo build --release -p view`, `bash scripts/package-bundle.sh stage <host-triple> target/release/view <root>`, `archive`, `cargo run --release -p view-harness --bin install-artifact -- --artifact <archive> --unsigned`. The two negative runs (engine removed; `--unsigned` dropped on an unsigned archive) are recorded with their failures.
- Commit: `test(release): a bundle installs into an empty folder and edits a file`
- Not verified here: macOS (`ssh mbp`, bundle staged there), Windows (`ssh winserver`), the signature step on a published archive (needs a tag and CI). All three are exit items.

## 7. Docs each unit owes

- **README** (Unit 4, moved from Next to Features; wording per `.claude/rules/docs.md`):
  - **`view doctor`.** One command lists what view found on this machine: your terminal, your editor, your config, your agent, your player and your browser. Each problem comes with the line that fixes it. `:View doctor` shows the same report inside a session.
  - Unit 8 adds one sentence: `view doctor --remote host` checks another machine before you open a session on it.
- **`docs/doctor.md`** (new in Unit 4, grown by Units 5 to 8): the command and its sections, the four verdict words, the exit codes, one table per section (row, what it means, what to do), the Try lines. Its sample is real rendered output.
- **`docs/config.md`** (Unit 2).
- **`docs/keymaps.md`** and **`docs/cheatsheet.md`** (Unit 7): `| :View doctor | shows what view found on this machine, in the notification history |`.
- **`docs/ai.md`** (Units 6, 9): the dated protocol paragraph; where the adapter comes from.
- **`docs/multigrid.md:49-50`** (Unit 4): the sentence that the doctor does not read the list is replaced by what the Try line says.
- **`docs/sessions.md`** (Unit 8).
- Before any push the README lists are audited against the table in `.claude/rules/docs.md`, and `check_prose_frames` passes on every page touched.

## 8. Exit

- **Captures under the user's config:**
  - `view doctor` on this host, full text, pasted into `docs/doctor.md`
  - `view doctor config`
  - `:View doctor` in a session with the user's plugins, tiles look and nvim look
  - `view doctor --remote mbp`, with and without `--nvim-bin`
  - `view doctor` inside tmux with passthrough off, then on
  - a 263x88 recorder replay of `:View doctor` opened and scrolled
  - the install harness output from Unit 10 on this host
  - the user's Termius pass for the streak
- **Host-blocked, recorded as owed:**
  - `ssh mbp`: `view doctor` (app-bundle browser, Homebrew PATH), the install harness on a macOS bundle
  - `ssh winserver`: `view doctor` (assumed terminal, `node.exe`, `npm.cmd`), the install harness on the Windows zip
  - a graphics terminal: the pictures row reading `pixels`
  - CI and a tag: the adapter job in `release.yml`, `cosign verify-blob` in the install harness
- **Install after every landed unit** to `~/.local/bin/view` (roadmap :473).

## 9. Rulings needed

1. **R1, what "the adapter ships with the release" means.** The adapter needs 277 npm packages installed by `npm ci`, with per-OS entries (§0). Shipping the tarball saves one download and first use still needs the npm registry. Choices: (a) ship the tarball only, and say so (Unit 9 as written); (b) also ship the installed packages per platform, which makes first use work offline and grows every archive by an amount nobody has measured; (c) ship nothing and keep the download, leaving Unit 9 as the source row alone. Unit 9 builds (a) and does not block on this.
2. **R2, whether a release may be tagged to close T17.** The signature step and the adapter job run only on a tag. Units 9 and 10 are complete locally without one. Only the user decides when the first tag is cut.
