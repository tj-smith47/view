# Benchmarking

The maintainer-facing half of [performance](performance.md): how the numbers
on that page are produced, what every recorded cell is called, and how a bar
is re-seated. That page is written for someone deciding whether view is fast
enough to use; this one is written for whoever runs the harness.

## What a cell states

Every `[[budget]]` row in `crates/view-bench/budgets.toml` declares what it
means to a person, and the loader refuses a row that does not:

```toml
[[budget]]
spec_row = "Launch -> the settled screen, real config"
scenario = "startup"
metric   = "settled_ratio_p50"
max      = 1.0
kind     = "felt"            # felt | diagnostic | resource
felt     = "launch -> the screen you can start working in (tree, tabline, statusline settled), paired with nvim on the same host in the same run"
config   = "real"            # real (a plugin config a person runs) | fixture
```

- **felt** is a moment somebody lives through. It runs on the login-shaped
  `user` fixture, alternating with bare Neovim, and `bench.rs`'s
  `every_felt_bound_is_seated_on_the_config_it_claims` fails the build if the
  matrix seats it anywhere else. The exceptions are the rows with no
  bare-Neovim counterpart to pair against (view's own picker, the engine-wedge
  banner); each is listed in `view_harness::budgets::UNPAIRED_FELT` with its
  grounds, and a felt row that is neither is refused at load.
- **diagnostic** explains a felt row's number and never stands alone. It
  names the row it decomposes (`decomposes = "startup.settled_ratio_p50"`),
  the spec row says "Diagnostic", and it is never quoted as a win.
- **resource** is a footprint. No speed language attaches to it at all.

`scripts/check-budget-drift.sh` holds both halves: every number in the file
must appear in the spec row it names, every diagnostic and resource row's
spec text must say which it is, and neither `README.md` nor
`docs/performance.md` may name a metric identifier at all. Those two pages
state moments in words ("the key reaches Neovim in under a tenth of a
millisecond"); identifiers live here.

## How we measure

Every latency comparison is *paired*: one invocation launches view and bare
Neovim alternately under the same config, and interleaves their samples.
1000 samples per cell. `task perf-audit` reproduces the full matrix;
`task bench` runs the gated subset CI uses.

On macOS every timed target holds a power assertion for the length of its
run (`scripts/hold-awake.sh`, fronting each harness in `Taskfile.yml`): the
host takes unattended maintenance sleeps, and a Mach monotonic clock does
not advance across one, so a cell measured through a sleep is a number
nothing produced. Reach a measurement through its `task` target and the
assertion comes with it.

The engine is pinned (`.engine-pin`, currently Neovim `v0.12.4`) and the
harness verifies the binary on `PATH` actually reports that version before
recording anything. Plugin-heavy cells use a committed lazy.nvim fixture
with 15 plugins pinned by its `lazy-lock.json`, driven through a real pty.

### The three first-paint configs

Cold start is measured against three named fixtures, and every first-paint
number below says which one it belongs to:

| fixture | what it is |
|---|---|
| `minimal` | no plugins at all: nvim's own startup and nothing else |
| `heavy` | the committed 15-plugin lazy.nvim stack, loaded as that fixture's spec asks |
| `user` | the same pinned plugin set arranged as a login: a `lua/config` module tree, a leader, a colorscheme, and `setup()` called on every plugin the cache holds |

The `user` fixture is generated at run time from the plugin cache the
harness already keeps, and none of it is committed: its plugin set *is*
whatever that cache holds, and it shares the cache with `heavy` by carrying
the same lockfile, so a run installs nothing.

Its delta over `heavy` comes from the shape of the config. Both load their
top-level plugins eagerly and both enable treesitter highlighting. What `user`
adds is what a config file carries and a compat fixture does not: 17 options set
before the plugins load, five leader mappings, two autocommands, the `habamax`
colorscheme, the two plugins `heavy` carries only as dependencies loaded as spec
entries of their own, and `setup()` on every plugin through one generic pass.
What that costs through a pty is what its recorded row answers; headless, the
two start within a few milliseconds of each other. A real config is what
decides how long view's startup shell sits on screen saying it is waiting
for Neovim.

Two run-time notes for anyone recording it. The fixture is driven through
a real session first (`task user-fixture`, after `task compat` has filled
the plugin cache) as a precondition of a record run: a plugin that draws a
message where the content marker is read would otherwise land in the
number and pass as a reading. And a `first_paint` cell costs 100 warmup
plus 1000 measured cold spawns per side, so adding this one grows every
class's bench leg and every `task perf-audit` by roughly 2200 cold spawns,
about one `first_paint/heavy` again.

## Current numbers

Recorded baselines on a shared Linux dev host, whose `dev-linux` is the
default class of this page. A number here is that class's reading unless the
row or paragraph it stands in names another class, and it resolves against
the one fixture that unit names.


| What | view | bare Neovim | |
|---|---|---|---|
| UI shell painted, engine still loading, no plugins (p99) | `first_paint.shell_visible_cold_ms` **4.9 ms** | n/a | budget 50 ms |
| UI shell painted, engine still loading, 15-plugin lazy.nvim stack (p99) | `first_paint.shell_visible_cold_ms` **5.2 ms** | n/a | budget 50 ms |
| First paint, cold, no plugins, `minimal` (p99) | 24.3 ms | **22.7 ms** | `first_paint.marker_ratio_p99` reads ~1.07x slower, a diagnostic of the felt `startup.settled_ratio_p50` |
| First paint, cold, 15-plugin lazy.nvim stack, `heavy` (p99) | **67.9 ms** | 71.2 ms | `first_paint.marker_ratio_p99` reads ~0.95x, a diagnostic of the felt `startup.settled_ratio_p50` |
| First paint, cold, full login, `user` (p99) | `first_paint.marker_cold_ms` 72.4 ms | not recorded on its own | seated 2026-10-02 at `7f1762e8` with the ratios beside it (`first_paint.marker_ratio_p50` 1.039, `first_paint.marker_ratio_p99` 1.006) |
| Resident memory (PSS), view process only, no plugins | `memory.pss_mb` **8.51 MB** | n/a | budget was 150 MB |
| Redraw parsed to terminal write (p99) | `output_path.p99_ms` **0.13 ms** | n/a | budget 1 ms |
| Keystroke to cell change, steady typing, no plugins (p99) | `echo.view_p99_ms` 1.02 ms | 0.85 ms | `echo.ratio_p99` ~1.22x slower at the tail, where `echo.view_p99_ms` carries the bound; at the median `echo.ratio_p50` reads 1.251 |
| Keystroke to predicted glyph, no plugins, engine local (p99) | `echo_speculated.speculated_paint_p99_ms` **0.36 ms** | n/a | `echo_speculated.speculated_ratio_p50` reads 0.458 against the bare Neovim beside it. The injected round trips are a separate leg (`scripts/acceptance/remote-rtt.sh`) |
| Sustained scroll, 100k lines, no plugins (p99 staleness) | `scroll.staleness_p99_ms` 1.39 ms | n/a | budget 16 ms |
| Sustained scroll, 100k lines, 15-plugin lazy.nvim stack (p99 staleness) | `scroll.staleness_p99_ms` 1.47 ms | n/a | budget 16 ms |
| Sustained scroll, no plugins, versus Neovim | | | ~1.7x slower (`scroll.ratio_p50`, the paired ratio beside the felt `scroll.staleness_p99_ms`) |
| Sustained scroll, 15-plugin lazy.nvim stack, versus Neovim | | | ~2.0x slower (`scroll.ratio_p50`, the paired ratio beside the felt `scroll.staleness_p99_ms`) |

The two bare-Neovim first-paint figures are dev-linux pairs from the 2026-10-02
record at `7f1762e8`. The pairs taken before 2026-09-06 were withdrawn: both
sides are spawned on a pty the harness owns, and until that pty answered the DSR
that Neovim's tty startup writes behind its background-colour query, the bare
side waited out its own `vim.wait(100, ...)` on every cold sample, roughly 100
ms that view's side never paid, because view's engine owns no tty and never
asks. The pty answers it now (`view_oracle::pty`, pinned by
`view-bench/tests/nvim_arm_startup.rs`).

Both first-paint columns on a row are one run's interleaved pair. The record
took two runs of the whole matrix and kept the lower reading of each cell, so
one paragraph per fixture below names the run each number came from.

On `minimal` the bar is `first_paint.marker_cold_ms` 24.3 ms, from the second
run. That run's pair reads 15.22 ms p50 against bare nvim's 14.17 ms, which
is `first_paint.marker_ratio_p50` 1.074 and `first_paint.marker_ratio_p99`
1.068.

On `heavy` the bar is `first_paint.marker_cold_ms` 67.9 ms, from the second
run, whose p99 pair is `first_paint.marker_ratio_p99` 0.954. The first run's
pair reads 51.18 ms p50 against 47.65 ms, which is
`first_paint.marker_ratio_p50` 1.074.

On `user` the first run's pair reads 52.38 ms p50 against 50.42 ms, which is
`first_paint.marker_ratio_p50` 1.039 and the p99 pair's
`first_paint.marker_ratio_p99` 1.006.

view trails bare Neovim by 4-8% at the median on every paired cold cell, and
on `minimal` what it trails by is the post-VimEnter attach-plus-takeover round
trip the late-attach design pays serially, since Neovim's own TUI attaches
before init runs. Attribution past that outline is open work.

Both dev classes are re-seated: dev-linux from the 2026-10-02 record above, and
dev-macos from its own retake on mbp on 2026-09-06. `gh-linux` and `gh-macos`
are re-seated from the measured artifacts of bench run 35472867066, the first
gate run under the answering pty.

The `user` row is recorded, and each class states its own reading on its own
line, since a number belongs to one class and one fixture.

dev-linux holds `first_paint.marker_cold_ms` 72.374 ms and
`first_paint.shell_visible_cold_ms` 5.111 ms on the `user` fixture, with its
two ratios from the same 2026-10-02 record (`first_paint.marker_ratio_p50`
1.039, `first_paint.marker_ratio_p99` 1.006).

dev-macos holds `first_paint.marker_cold_ms` 87.563 ms and
`first_paint.shell_visible_cold_ms` 12.504 ms on the same `user` fixture,
with `first_paint.marker_ratio_p50` and `first_paint.marker_ratio_p99` both
reading 1.061 from its own retake.

`gh-linux` holds `first_paint.marker_cold_ms` 96.326 ms on the `user`
fixture, with `first_paint.marker_ratio_p50` 1.017 and
`first_paint.marker_ratio_p99` 0.920 seated from the measured artifact of
that gate run.

`gh-macos` holds `first_paint.marker_cold_ms` 169.099 ms on the same `user`
fixture, with `first_paint.marker_ratio_p50` 0.990 and
`first_paint.marker_ratio_p99` 1.006 seated from its own artifact of that
run.

All four classes record the cell, so a gate run reaches a verdict on it
everywhere. A class that loses it again records it the way it did here: the
dev classes in a quiet-host session each, the CI classes by re-seating from
the `bench-measured-<class>.toml` artifact their gate leg uploads (CI runs
no `--record` leg).

The first two rows are unpaired: view paints its shell before it has even
started the Neovim child, so bare Neovim has no comparable event. It shows
nothing until your config finishes loading.

The shell frame is nearly identical either way, because none of your config
has run yet at that point: `first_paint.shell_visible_cold_ms` reads 4.9 ms
on the plugin-free fixture.

On the 15-plugin stack the same `first_paint.shell_visible_cold_ms` reads
5.2 ms.

The no-plugins memory row is view's own process only: the embedded Neovim
engine is a separate process this budget excludes, so the bare-Neovim
column reads `n/a`.

### The real-config legs, and which classes still owe them

Every felt row is recorded on the `user` fixture, and the matrix seats six
cells there: `echo.user`, `echo_speculated.user`, `scroll.user`,
`flood.user`, `startup.user` and `reattach.user`. `reattach.user` is recorded
on dev-linux and gh-linux and has its own paragraph under the class table, and
the rest of this section up to that table is about the other five. dev-linux
records all five, re-recorded 2026-10-02 at `7f1762e8` on kernel 7.0.0-34 with
a view built by rustc 1.99.0. The record took two runs of the whole matrix and
kept the lower reading of each cell. The conditions those two runs were taken
under, which no cell records:

```text
2026-10-02  first run    1-minute load 2.05 rising to 7.15
                         null-pair calibration 2.8% at the start, 0.1% at the end
            second run   1-minute load 0.02 rising to 0.10
                         null-pair calibration 0.8% at the start, 4.5% at the end
```

Both runs' calibrations sit inside the floor that refuses a run.

| cell, `user` fixture | view | bare Neovim | reading |
|---|---|---|---|
| `startup.settled_ratio_p50` (`user`) | 54.320 ms p50 | 51.889 ms p50 | 1.047 against the 1.0 bar, unmet; the diagnostic `startup.server_delta_ms` reads 2.635 ms |
| `echo.ratio_p50`, `echo.view_p99_ms` (`user`) | 0.745 ms p50 from the second run, `echo.view_p99_ms` 1.461 ms p99 from the first | 0.622 ms p50 from the second run, 1.200 ms p99 from the first | `echo.ratio_p50` 1.198 against the 1.10 bar, unmet; the tail is inside its 8 ms bar, `echo.paired_delta_p99_ms` 0.769 ms |
| `echo_speculated.speculated_ratio_p50` (`user`) | 0.221 ms p50 from the second run, `echo_speculated.speculated_paint_p99_ms` 0.350 ms p99 from the first | 0.605 ms p50 from the second run, 1.221 ms p99 from the first | 0.366 against the 1.0 bar, met; a prediction answered 2999 of the 3000 samples and the rest can only understate it |
| `scroll.staleness_p99_ms` (`user`) | `scroll.staleness_p99_ms` 1.608 ms p99 | 1.008 ms p99 | inside the 16 ms bar; `scroll.ratio_p50` 1.631 and `scroll.ratio_p99` 1.595 are recorded on a shared class and not gated |
| `flood.cadence_p99_ms` (`user`) | `flood.cadence_p99_ms` 16.955 ms p99 | 17.35 ms p99 | 1.0 ms past the 16 ms frame, unmet on both sides; `flood.cadence_p99_ratio` 0.963, `flood.pace_ratio` 1.002, worst no-paint gap 44.3 ms reported and not gated |

On the plugin-free fixture `flood.cadence_p99_ms` reads 15.023 ms p99, inside
the 16 ms frame. The engine refreshes a terminal buffer on a fixed 10 ms
timer (`REFRESH_DELAY`, Neovim v0.12.4 `terminal.c:132`), and each side's
cadence is that timer plus one redraw.

dev-macos records all five on the same `user` fixture, taken 2026-10-01 on
mbp at `7f1762e8`, one cell to a run. The conditions those five runs were
taken under, which no cell records:

```text
2026-10-01  echo.user             1-minute load 4.90 falling to 1.56
                                  null-pair calibration 0.0% at the start, 1.1% at the end
            echo_speculated.user  1-minute load 1.44 falling to 0.91
                                  null-pair calibration 0.8% at the start, 1.5% at the end
            scroll.user           1-minute load 1.14 rising to 2.25
                                  null-pair calibration 0.1% at the start, 1.3% at the end
            flood.user            1-minute load 2.08 falling to 1.87
                                  null-pair calibration 0.9% at the start, 0.3% at the end
            startup.user          1-minute load 1.68 falling to 1.36
                                  null-pair calibration 0.1% at the start, 1.0% at the end
```

All five calibrations sit inside the floor that refuses a run.

On dev-macos `startup.settled_ratio_p50` reads 1.001 on the `user` fixture
against the 1.0 bar, unmet.

On dev-macos the diagnostic `startup.server_delta_ms` reads 2.730 ms on the
`user` fixture, inside its 5 ms bound.

On dev-macos `echo.ratio_p50` reads 1.162 on the `user` fixture against the
1.10 bar, unmet.

On dev-macos `echo.view_p99_ms` reads 7.038 ms p99 on the `user` fixture
against its 8 ms bar, met, and `echo.paired_delta_p99_ms` reads 5.617 ms.

On dev-macos `echo_speculated.speculated_ratio_p50` reads 0.262 on the `user`
fixture against the 1.0 bar, met, and `echo_speculated.speculated_paint_p99_ms`
reads 1.132 ms p99.

On dev-macos `scroll.staleness_p99_ms` reads 8.392 ms p99 on the `user`
fixture, inside the 16 ms bar, and `scroll.ratio_p50` 1.974 and
`scroll.ratio_p99` 1.460 are recorded and not gated.

On dev-macos `flood.cadence_p99_ms` reads 13.494 ms p99 on the `user` fixture,
inside the 16 ms frame, with `flood.cadence_p99_ratio` 1.006 and
`flood.pace_ratio` 1.010.

The unmet cells on each dev class are `[[shortfall]]` entries in the
ledger, `crates/view-bench/budgets.toml`, each accepted at its recorded value
with its bar untouched. Which class holds the five:

| class | the five `user` cells | how each is seated |
|---|---|---|
| `dev-linux` | all five recorded | -- |
| `dev-macos` | all five recorded | a quiet-window session on mbp, `task user-fixture` first |
| `gh-linux` | all five recorded | seated from the `bench-measured-gh-linux.toml` artifact its gate leg uploaded |
| `gh-macos` | all five recorded | the same seating from `bench-measured-gh-macos.toml` |
| `controlled-linux` | all five unseated | the matrix runs all five there and nothing scopes them away; its baseline holds no cell for any of them today, and it is the one class that loads the budget table, so a quiet-window recording there is what would attest the felt bars |

An owed cell is committed empty with a `[withdrawn.<scenario>.user]` reason
beside it. A gate run reports that state loudly (`GATE COVERAGE FAIL`), and an
owed cell is never filled from the plugin-free leg's number. `controlled-linux`
carries no withdrawal for them because it carries no cell either: it is recorded
on demand, outside any gate, and a run of `--all` there selects the same five.

`reattach.settled_ratio_p50` is the felt row of `reattach.user`:
`view --connect` to a running session until the screen it left is showing
again, paired with `nvim --remote-ui` against a headless server on the same
config.

On dev-linux `reattach.settled_ratio_p50` reads 4.533 on the `user` fixture
against the 1.0 bar, unmet and ledgered as a `[[shortfall]]`, recorded
2026-12-04 at `3ad41e7f`.

The hosted Linux runner records the cell from the measured artifact of bench
run 50649968566. Two shared classes still owe the cell and commit it empty
with a `[withdrawn.reattach.user]` reason: the Mac dev host and the hosted
macOS runner. The controlled class holds no cell for it, as it holds none for
the five.

| cell, `user` fixture | view | bare Neovim | reading |
|---|---|---|---|
| `reattach.settled_ratio_p50` (`user`) | 19.136 ms p50 | 4.222 ms p50 | 4.533 against the 1.0 bar, unmet |

The key path over a detachable session, `detach_input.key_to_rpc_p99_us` on
`minimal`, is a diagnostic of `echo.view_p99_ms`. It runs on
`controlled-linux` alone.

On controlled-linux `detach_input.key_to_rpc_p99_us` reads 68.199 us p99 on
the `minimal` fixture, inside its 100 us bar.

Typing in the editor while a video plays in a tile beside it has two cells on
`minimal`, `live_tile_input.key_to_rpc_p99_us` and `live_tile_output.p99_ms`.
Both are diagnostics of `echo.view_p99_ms`, held to the bars the input-path and
output-path rows carry. The tile's frames come from view's stub producer, which
the bench build turns on with `VIEW_LIVE_STUB_FPS`. The session answers the full
tier, so the tile is drawn for a terminal that shows pictures and reads each
frame from a temporary file. That is what a person on a graphics terminal gets,
and it is the tier where a video plays at up to 30 frames a second, the rate the
stub is asked for. The driver finds the tile by its placeholder cells and counts
one picture transmission per frame in the bytes view writes. A row fails when
the tile is missing, when its stream sends fewer than two frames before the
first sample, or when no frame arrives within two seconds of the last one. On
the output cell a write the painter announces as the picture's or the agent
panel's is counted apart, and a sample whose redraw was paired with such a write
is skipped and counted, held to the share the unexplained paints are. A sample
closes on the first write after view takes the redraw in. A frame view drew
before that, empty or carrying the tile or the panel, is part of the reading.
Both cells run on `controlled-linux` alone.

On controlled-linux `live_tile_input.key_to_rpc_p99_us` reads 57.131 us p99 on
the `minimal` fixture, inside its 100 us bar.

On controlled-linux `live_tile_output.p99_ms` reads 0.562 ms p99 on the
`minimal` fixture, inside its 1 ms bar.

Recording them is one quiet-host session per class:

```
$ task user-fixture     # after task compat has filled the plugin cache
$ CLASS=controlled-linux task bench -- --scenario startup --fixture user --record
```

What the five cost a gate leg, per class, from the harness's own sample counts
(`--warmup 100 --samples 1000 --trials 3`): `startup.user` is a cold scenario,
so it spawns both editors once per sample, 2200 process spawns, the same shape
and cost as one `first_paint` cell. The other four spawn a session and drive it:
`echo.user`, `echo_speculated.user` and `scroll.user` spawn one session per side
(2 spawns) and drive `trials x (warmup + samples)` = 3300 samples per side,
paced by the driver's own inter-sample sleep (5 ms on echo), so roughly 30 s
each; `flood.user` spawns a session per side per trial (6 spawns) and runs the
15 s flood window in each, so 1.5 min. A side still short of the 1000-gap floor
at 15 s samples on until it holds the floor, up to 30 s. The floor for a spawn
is the class's own recorded `first_paint.marker_cold_ms`, and `startup.user`
alone pays 2200 of them:

| leg | cold spawn | `startup.user` floor |
|---|---|---|
| `gh-linux` | `first_paint.marker_cold_ms` on `user` 96.3 ms | >= 3.5 min |
| `gh-macos` | `first_paint.marker_cold_ms` on `user` 169.1 ms | >= 6.2 min |

The four session cells add ~3 min on top of that, both legs.

### Memory equivalence, 15-plugin lazy.nvim stack

Under the committed 15-plugin lazy.nvim fixture, the same standard workload,
recorded diagnostically and outside the CI gate
(`task bench -- --scenario memory --fixture heavy --class dev-linux`):

| reading | PSS |
|---|---|
| bare Neovim, whole process | 4.39 MB |
| view, own process only (excludes its Neovim child) | 5.00 MB |
| view, own process + embedded Neovim engine child (tree) | **27.96 MB** |

The first two rows measure different things: view's own-process number
excludes the Neovim child it spawns, the same exclusion the no-plugins row
above documents. The tree row sums view's process and its embedded
engine's: 27.96 MB of resident memory for view and its engine together,
where bare Neovim's whole process reads 4.39 MB. A footprint is a resource
row and states no speed.

lazy.nvim defers most of the 15 plugins until their trigger event fires, and
the standard workload (opening and paging through plain text buffers) never
fires one. This reading is each side settled after that workload, and a plugin
stack can cost more once its triggers do fire.

The table was taken on an earlier day than the plugin-free seat. That seat,
`memory.pss_mb`, reads 8.51 MB, recorded 2026-10-02 at `7f1762e8`.

## The typing gap

Steady typing trails bare Neovim on every leg, and sustained scrolling
trails it further. One line per leg, because each number is one fixture's:

| leg | steady typing | sustained scroll |
|---|---|---|
| plugin-free (`minimal`) | `echo.ratio_p50` 1.251, about 25% | `scroll.ratio_p50` 1.731, the paired figure beside the felt `scroll.staleness_p99_ms` |
| 15-plugin stack (`heavy`) | `echo.ratio_p50` 1.250, about 25% | `scroll.ratio_p50` 1.960, the same paired figure |
| login-shaped (`user`) | `echo.ratio_p50` 1.198, about 20% | `scroll.ratio_p50` 1.631 |

Neovim ships its own out-of-process TUI, and the control leg measures it
under the identical protocol:

| leg | Neovim's own TUI driving a headless Neovim |
|---|---|
| plugin-free (`minimal`) | `echo_control.control_ratio_p50` 0.996 |
| 15-plugin stack (`heavy`) | `echo_control.control_ratio_p50` 1.014 |

Speaking the protocol from another process costs nothing this class can
measure, so the gap is view's own code. Three earlier theories, a
thread-hop cost floor, the pty transport, and the measurement
instrumentation itself, also failed to survive measurement; each retraction
is recorded in the design spec.

A tapped build times every stage of a keystroke's round trip, and the largest
stage view owned was the handoff to a background thread whose only job was
writing bytes to a pipe. That thread exists so a wedged Neovim stalls a
background thread while the screen keeps painting, and the requirement on the
write is that it never *block*. The main loop now writes the bytes itself
whenever the pipe has signalled it can accept them and nothing is queued ahead.
Skipping the ~40 µs cost of waking an idle core accounts for most of the
improvement; the paired before-and-after readings that recorded it are in the
commit that landed the change.

Everything that remains is measured. Of the ~644 µs from keypress to
glyph, 366 are spent inside Neovim itself, 80 in the OS's terminal plumbing
before view sees anything, and 36 in the terminal emulator drawing the
result. view's own share is 139 µs: 71 carrying the keystroke in, 68
painting the answer. About half of the 71 is one structural cost, handing
the keystroke from the thread that reads the terminal to the thread that
owns editor state, which has to happen because view must decide whether a
key belongs to Neovim or to view's own UI. No other stage on either path
exceeds 21 µs.

*Measured 2026-08-03 (`df411f19`). The largest item above, the
key-decoded->loop-wake hop (49.1 µs p50 in this decomposition; 52.4 µs
p50 in the reading taken immediately before the change), has since collapsed
to 13.9 µs p50 with the input-thread/runtime-loop unification
(spec:97-99's 2026-08-09 adjudication). This decomposition's ~644 µs
total predates that change and reads high.*

## Bisecting, and A/B on the quiet host

A paired measurement of the same scenario against the binary from two
revisions is built by `scripts/ab-build.sh`:

```
$ bash scripts/ab-build.sh 6ed8bc9 f63f7d0
before: ~/.cache/view-ab/before/target/release/view
after:  ~/.cache/view-ab/after/target/release/view
$ task bench -- --scenario scroll --fixture minimal --class dev-linux \
      --view-bin ~/.cache/view-ab/before/target/release/view
$ task bench -- --scenario scroll --fixture minimal --class dev-linux \
      --view-bin ~/.cache/view-ab/after/target/release/view
```

Each side is exported with `git archive` into its own tree and built with
its own `CARGO_TARGET_DIR`, and the script refuses to hand back two
byte-identical binaries. Both rules come from one incident: a pair built
through a single shared target dir compiled nothing on the second build,
since cargo's dep-info still named the first tree's files, all of them
fresh, and the run reported a null result that was really the same binary
measured twice.

A bisect is the same loop with one revision per step (`git archive <sha>`
into a scratch tree, one target dir of its own, then the bench cell), which
is how the gh-runner regression window was narrowed to a single pair of
revisions.

Everything under "How we measure" still applies: the host has to be quiet,
and its class has to be declared.

## How budgets are enforced

Budgets are recorded per machine class and regression-gated: a change that
makes any tracked metric worse fails the build. Each metric is also checked
against the design spec's own budget as well as the last recorded value.

A machine's class is declared by whoever runs it:
`CLASS=controlled-linux task bench` (and the same word on `task perf-audit` and
`task acceptance`) says this host is quiet enough for the tail metrics and the
controlled-only budget rows. `task bench` refuses a run that declares no
class. Undeclared, `task acceptance` takes a host as `dev-<platform>` and
`task perf-audit` takes it as `dev-linux`. The acceptance legs whose bound is
armed on a controlled class alone (today the RTT-injection proof,
`scripts/acceptance/remote-rtt.sh`) announce a skip and pass, since no bar was
recorded for them.

Where a metric does not yet meet its spec budget, it is listed in
`crates/view-bench/budgets.toml` with the value it was accepted at and a
written reason. The build fails if a new shortfall appears, if a listed one
gets worse, or if a listed one is fixed but left on the list.

## Re-seating a bar, or re-sizing the spread it gates under

A recorded bar only ratchets down as far as the class's published spread says
ordinary runs move, and `--record` refuses a measurement further below it than
that. Moving such a bar takes a campaign (N gated replicates of the same cells
on a quiet host), and that campaign is a mode of the tool that already measures:

```
$ task bench -- --scenario scroll --fixture minimal --class dev-macos --campaign 8
campaign on class dev-macos: 8 included replicate(s) wanted, at most 16 run(s) over 1 cell(s) = up to 16 cell measurement(s), excluding any replicate whose pre-run host load exceeds 2
CAMPAIGN scroll/minimal dev-macos: replicate 1 (included 1/8)  load 1.42  brackets 1.0204/1.0311  ratio_p50 2.2810  INCLUDED
CAMPAIGN dev-macos: replicate 1 took 4m12s; 8 included ~= 33m36s, the 16-run cap ~= 1h07m
CAMPAIGN scroll/minimal dev-macos: replicate 2 (included 1/8)  load 2.31  brackets 1.0290/1.0402  ratio_p50 2.4020  EXCLUDED (load > 2), replacing
...
CAMPAIGN dev-macos: 8 included of 11 run
  scroll/minimal ratio_p50: median 2.2725  half-width 1.37%  worst 2.3094  proposes "scroll.minimal.ratio_p50" = 1.03
CAMPAIGN wrote crates/view-bench/baselines/dev-macos.campaign.toml (seats, factors, draws)
```

Each replicate is a full `--record`-grade measurement, null-pair calibration
brackets included. Those brackets are printed and recorded per replicate, so
an included draw that sat just under the floor is visible as such. A
replicate whose pre-run load exceeds `--max-load` (2 by default, the value
its own help prints) is published as an excluded draw and replaced, and one
that refuses its own measurement is replaced too. Past twice the wanted
replicates the campaign refuses, naming every load it saw.

Nothing caps how many cells a campaign may span (`--all` is a legal
request), so the tool states the magnitude: the start line gives the cell
measurements the cap permits, and once the first replicate lands it
projects the wanted band and the cap from that replicate's own measured
cost.

The file it writes is a proposal and nothing reads it: it carries each
cell's proposed seat (its median), the headroom factor that seat and its
draws size under the same three-leg rule the characterization walk
re-checks a published factor with, and the `[draws]` tables that let the
walk do so. Committing a campaign means reviewing that file and moving its
contents into `baselines/<class>.toml` and `baselines/<class>.headroom.toml`.
The tool proposes, the diff decides.
