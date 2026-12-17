# view — Design Spec

Date: 2026-07-17
Status: awaiting user approval
Scope: product definition and architecture for v0.1 plus the strangler runway.
Implementation plans are derived from this document; they do not override it.

---

## 1. Product definition

**view is the first fully native AI-first TUI terminal editor for agentic
development.** It is Neovim (painless migration), written in Rust (objectively
faster), with a modern, cohesive — but still configurable — UI.

That is the differentiator. Everything below is how it is delivered: the three
contracts are the benefits that follow from it, the performance mandate (§3) is
a quality bar rather than the reason the product exists, and the moat (§13.2)
is what makes the strangler roadmap (§15) possible. The AI architecture that
the positioning rests on is §10, not an appendix to the editor.

Structurally, **view** is a terminal-first modal editor whose engine is an
embedded, pinned Neovim. It makes three contracts to its users:

1. **Painless migration.** Your `init.lua`, plugins, LSP servers, and treesitter
   config run unmodified, because a real Neovim runs them. Compat is total by
   construction, not by reimplementation.
2. **Objectively faster, smoother UX than nvim.** Not "feels nice" — measured,
   budgeted, CI-gated, and published (uv-over-poetry level noticeable). See §3.
3. **A modern, coherent UI out of the box.** One design system, flicker-free,
   zero-config. The polish today's users assemble from noice + telescope +
   lualine + nvim-notify + which-key — native, instant, and consistent, with
   native features in the spirit of what nvim added over vi (§9), and native
   AI-agent integration (§10).

```bash
$ view .                    # your init.lua just works
$ view --nvim-bin ~/nvim    # override the bundled engine
$ view --tier basic         # force a terminal capability tier
$ view --clean              # no user config: "view bug or config bug" in one command
$ view doctor               # engine/terminal/config diagnostics
```

### Non-goals (v0.1)

- Reimplementing editing semantics, vimscript, or the nvim Lua API. The engine
  owns them; the strangler (§15) replaces subsystems only behind the oracle.
- Config migration tooling — because no migration exists to tool. The embedded
  engine resolves the user's existing nvim config exactly as bare nvim does
  (§5.4); "porting" is zero actions. What view will never do is wrap, patch, or
  generate that config: `init.lua` is never touched.
- Vim (non-neo) support.
- Collaborative editing.

### Strategic context (from 2026-07-17 market research)

The intersection "TUI editor + modern UI + native features + runs real nvim
plugins" is unoccupied. Nobody anywhere has reimplemented the nvim Lua API
(~1,300 functions + vimscript + Ex + LuaJIT ffi, measured against nvim 0.12.4);
the proven compat path is embedding real nvim (Neovide lineage). view handles
nvim's `:detach`, `:connect` and `:restart`, and sessions started with
`view --detachable` survive detach and a lost terminal (§5.6). Zed is architecturally locked out
(CRDT buffer vs nvim buffer ownership), Helix ideologically. The durable moat is
the differential oracle and accumulated compat/perf evidence, not the code.

---

## 2. Engine contract (decided)

**C1 — embed at the RPC seam.** view spawns `nvim --embed`, attaches as an
external UI, and treats nvim as the sole owner of all buffer text and editing
semantics, forever mediated by msgpack-RPC. Strangling happens subsystem by
subsystem behind the differential oracle (§14), never by forking nvim's C.

Rejected alternatives, recorded for the decision log (§18): in-tree C fork
(neomacs play — upstream C merge treadmill; remains the escape hatch if the RPC
seam ever becomes the ceiling) and clean-room reimplementation (unattempted by
anyone including funded teams; incompatible with an always-working editor).

**Single source of truth rule (hard rule):** no view subsystem may hold buffer
text as authoritative state. Native features act on buffers exclusively via RPC
(`Effect::Rpc`). This is the vscode-neovim desync bug class made
unrepresentable.

---

## 3. Performance mandate

Performance is a standing contract, not a phase. Every design choice in every
implementation plan must state its latency/allocation consequences; every phase
lands with its benchmarks. "We are not done if we cannot objectively say there
is a faster, smoother UX over nvim."

### 3.1 Budgets (CI-gated once the harness lands, P3)

| Metric | Budget | Measured how |
|---|---|---|
| view input path: key event read from the terminal → RPC bytes written | **dev-linux p99 ≤ 100 µs; dev-macos UNMEASURED — no budget.** **The bar amendment of 2026-07-26 is withdrawn 2026-07-27.** That amendment moved the bar to 232 µs, which was the then-recorded 154.749 µs × `ABSOLUTE_HEADROOM` 1.5 — a bound computed from the very measurement it bounds, and therefore one no measurement can fail. It was a self-referential bar wearing a budget's clothes, and it is retracted. The original `p99 ≤ 100 µs` stands again, because a budget stated before anything was measured is a promise and a budget derived from a measurement is a restatement. The gap to it closed on 2026-08-01: **dev-linux measures 88.965 µs p99, inside the 100 µs bar** (117.739 on 2026-07-27, 154.749 before the writer hop was collapsed; the `[[shortfall]]` in `crates/view-bench/budgets.toml` that carried the gap is spent and deleted). How much room is left is now known rather than guessed: the one cross-thread hop this path is architecturally required to make — input thread → runtime loop, because the model decides whether a key is view's own or nvim's — costs **80.0 µs p99 by itself** on this class, measured without the editor in the way by `cargo bench -p view-core --bench input_handoff` at a 10 ms idle gap (the gap steady typing actually presents). So 100 µs leaves roughly 20 µs for the model dispatch, the msgpack encode, the writability poll and the write. Closing it means removing that hop, not tuning around it; see the `echo` row for what that would take. **The boundary amendment of 2026-07-26 stands** — only the number is withdrawn. *The boundary was wrong*: it opened at the harness writing a byte to the pty master, so the largest single segment of the interval was the OS pty transport (dev-linux 78.6 µs p50 of a 233 µs whole), which no view code schedules. The boundary now opens at view's own key-read tap; the excluded prologue is still reported as the `pty->key-read` segment, as evidence rather than as a bar. **Caveat on the exclusion:** the key-read tap fires *after* `crossterm::event::read()` returns a parsed event, so crossterm's read and parse — view-controllable dependency code — sit inside the excluded segment and their share has never been isolated. A tap pair splitting raw-byte-readable from event-parsed would bound it. **Correction to an earlier claim in this row:** it previously asserted 100 µs was "physically inconsistent with the architecture". That is an overstatement and is withdrawn. At the *new* boundary the gated interval measures ~87 µs p50 on dev-linux and ~75 µs p50 on bare-metal mbp — both under 100 µs. What is actually established is narrower, and 2026-07-27 sharpened it further: the p99 target is missed on this shared virtualized host by 18%, not by a margin that indicts the architecture, and 80 of the 117.7 µs is the one hop the architecture requires. "Unreachable" was also asserted here previously and is likewise withdrawn — it was never measured. A quiet bare-metal p99 at the new boundary has never been measured either, and until it is, no claim about the architecture's floor on other hardware is supported. What remains inside the boundary was **two** thread transitions — input thread → runtime loop → RPC writer thread — of which only the first is mandated by "the paint loop never awaits RPC". The second is now gone: the runtime loop writes the RPC bytes itself when the pipe has said it can accept them and nothing is queued ahead (`crates/view-engine/src/outbox.rs`), which preserves both the non-blocking and the ordering guarantees the writer thread was there to provide. That took `rpc-handoff->rpc-written` from 42.5 to 10.5 µs p50, and the whole row from 154.7 to 117.7 µs p99. **The previously unreconciled inconsistency is resolved.** This row and line 89 disagreed by an order of magnitude on what a cross-thread wake costs (1.2–4.4 µs against 44.7 + 32.8 µs), and ~70 µs of the interval carried an unverified attribution as a result. Direct measurement of the production channel primitive shows both figures are right and neither is a wake's "cost": **a hop's price is set by how deeply the receiving core has parked, not by the channel.** The same `SyncSender` handoff measures 7.5 µs p50 after 50 µs of idle and 36.0 µs p50 / 80.0 µs p99 after 10 ms — a 5× spread over idle depth alone. Steady typing parks the receiver for a keystroke interval, so the editor always pays the deep end, while a microbenchmark that sends in a tight loop never lets the receiver park and measures the shallow end. Current decomposition (2026-07-27, 3000 samples, chain resolved on all of them, 0 ambiguous wakes, 0 repeated round tags): `key-decoded->loop-wake` 49.1 µs p50 / 91.0 p99 (the mandated hop), `loop-wake->rpc-handoff` 11.4 / 24.9 (view CPU: `update()` plus the msgpack encode), `rpc-handoff->rpc-written` 10.5 / 22.7 (the poll and the inline write). Evidence: `.claude/measurements/2026-07-26-the-input-gap-is-thread-hops-not-cpu.md` and `.claude/measurements/2026-07-27-collapsing-the-writer-hop.md`. Recorded floor: **dev-linux 80.682 µs (machine-recorded 2026-08-01, inside the 100 µs bar; the shortfall that carried the earlier 117.739 is spent and deleted).** The dev-macos floor previously stated here as "230.0 µs" **was never measured** — it was a hand-derived value, the only round number in a baseline file whose every recorded metric carries six or more decimals, and the 350 µs budget that rested on it is withdrawn along with it. dev-macos gates nothing on this row until a real capture exists. Evidence: `.claude/measurements/2026-07-26-input-path-boundary-and-tap-cost.md` **Correction 2026-08-10:** the hop this row measured at 80.0 µs p99 and prescribed removing is gone -- `219f532` (input-thread/runtime-loop unification) collapsed it by decoding keys inline in the runtime's own poll loop instead of hopping them from a dedicated input thread, taking `key-decoded->loop-wake` p50 52.4 -> 13.9 µs and p99 95.9 -> 28.4 µs on dev-linux. The "Recorded floor" above (dev-linux 80.682 µs, 2026-08-01) predates that change and is superseded. The tree's current baseline is `key_to_rpc_p99_us = 59.332` in `crates/view-bench/baselines/dev-linux.toml` (campaign-logged median, hand-edited at `9547077`; six-of-six kept legs spanning 40.2-60.8 µs, attributed to a host-side level shift rather than a view regression), still inside the 100 µs bar at 1.15x headroom (59.332 x 1.15 = 68.232). **Correction 2026-08-21:** that 59.332 is superseded and is no longer the tree's value. The current recorded baseline is `key_to_rpc_p99_us = 70.077` (`crates/view-bench/baselines/dev-linux.toml`, machine-recorded at `b898427`), still inside the bar at this class's published 1.15 spread (70.077 x 1.15 = 80.589). The cell was **deleted before that recording rather than ratcheted onto**, which is why the number moved upward at all: the 59.332 bar was taken on 2026-08-18, before the sample anchor was redefined at `60fa2e7`, so it held a quantity the harness no longer produces, and the min-ratchet would have kept the stale number and read the honest one as a regression. The direction is the one the redefinition predicts — walking past a stray writer-thread tap can only close the interval later — so the rise is a change of quantity, not of view. The same window recorded this cell at 66.427 on controlled-linux, the class the budget actually attests on. This row's prose above (the hop-cost decomposition, "closing it means removing that hop") is retained as the historical record of the measurement that motivated the unification, not as the current architecture **Diagnostic:** this interval is a segment of the keypress-to-glyph moment the `echo` row below states (`echo.view_p99_ms`), never a moment of its own -- a hundred microseconds is far under anything a person can perceive, so the row explains that moment's number and is never cited as a win. | pty harness, §13.4 |
| view output path: redraw event parsed → terminal write | p99 ≤ 1 ms **Diagnostic:** a segment of the same keypress-to-glyph moment (and of the scroll row's), never a moment of its own. | pty harness |
| view input path, AI session active: key event read from the terminal → RPC bytes written (`ai_session_active`) | **p99 ≤ 100 µs, controlled-linux — the same bar the session-absent input-path row above carries, and deliberately not a number computed from this row's own first recording.** This row exists to hold one claim to a measurement instead of an assertion: with an agent session live on screen and a turn streaming into the panel, the editor's input path must not degrade. The honest way to state that is that the bar does not move — the gated interval is the same `key_to_rpc_p99_us` the input-path row measures, so the AI-present number is held to the AI-absent promise. A bar derived from the first recording instead would be the defect that withdrew that row's own 232 µs bar. First recorded on controlled-linux 2026-08-21 at **70.865 µs**, inside the bar, in a quiet window with this host's peer session stopped. The regression ratchet is the tighter of the two today (70.865 × the 1.5 default absolute headroom = 106.3 µs; no measured spread is published for this class yet), which is the intended relationship the first-paint row below describes rather than a redundancy **Diagnostic:** the session-active reading of the same segment; it explains the number the felt `echo.view_p99_ms` row states, under an agent turn, and carries no claim of its own. | pty harness, §13.4, with the fixture agent streaming |
| view output path, agent response streaming: redraw event parsed → terminal write (`ai_streaming`) | **p99 ≤ 1 ms, controlled-linux — the same bar the session-absent output-path row above carries**, for the reason the AI input-path row states: the gated interval is the identical `p99_ms` that row measures, and the claim being held is that a turn streaming into the agent panel does not degrade the paint path, which is exactly the statement that the bar does not move. First recorded on controlled-linux 2026-08-21 at **0.4306 ms**, inside the bar, in the same quiet window; re-recorded 2026-12-17 at **0.3961 ms** once the sampler paired each redraw with the frame that carries it; the ratchet is again the tighter instrument today (0.3961 × 1.5 = 0.5942 ms). What this row puts under measurement is the panel's own render: across the recording window's own draws, `draw-start→flush-start` reads **17.2–20.6 µs p50 with no session on screen** (three `output_path` draws) against **153.8–231.5 µs p50 while a turn streams** (three `ai_streaming` draws) — non-overlapping groups an order of magnitude apart, stated as ranges because the streaming spread is wide and its low draw flatters the comparison. That segment is evidence, bounded by nothing; the gated statistic is the whole boundary interval. Every frame the panel explains is attributed through the tap channel rather than assumed — 43, 45 and 70 of 3300 keystrokes across those three draws, with no paint left unexplained on any of them. Evidence: `.claude/measurements/2026-08-21-ai-panel-render-segment.md` **Diagnostic:** the streaming reading of the same output segment, on the same terms: it explains the number the felt `echo.view_p99_ms` row states and carries no claim of its own. | pty harness, paired with the fixture agent streaming, every panel paint attributed through the tap channel |
| view input path, two agents streaming: key event read from the terminal → RPC bytes written (`ai_fleet_active`) | **p99 ≤ 100 µs, controlled-linux**, the bar the single-agent input-path row above carries. **Diagnostic:** a segment of the keypress-to-glyph moment with two agents running and the front one streaming on screen, never a moment of its own. | pty harness, bench-taps build, two stub agents |
| view input path, video tile streaming on a graphics terminal: key event read from the terminal → RPC bytes written (`live_tile_input`) | **p99 ≤ 100 µs, controlled-linux**, the bar the input-path row above carries. Measured on the full tier, kitty graphics with the temp-file medium, where a video is capped at 30 fps, with the stub producer streaming at that rate. First recorded on controlled-linux 2026-12-17 at **57.131 µs**, inside the bar. **Diagnostic:** a segment of the keypress-to-glyph moment with a video playing in a tile beside the editor, never a moment of its own. | pty harness, bench-taps build, stub frame producer |
| view output path, video tile streaming on a graphics terminal: redraw event parsed → terminal write (`live_tile_output`) | **p99 ≤ 1 ms, controlled-linux**, the bar the output-path row above carries. Measured on the full tier, kitty graphics with the temp-file medium, where a video is capped at 30 fps; the picture's own writes are counted apart, and samples paired with them are skipped and counted. First recorded on controlled-linux 2026-12-17 at **0.562 ms**, inside the bar. **Diagnostic:** a segment of the keypress-to-glyph moment with a video playing in a tile beside the editor, never a moment of its own. | pty harness, bench-taps build, stub frame producer |
| view input path over a detachable session: key event read from the terminal → RPC bytes written (`detach_input`) | **p99 ≤ 100 µs, controlled-linux**, the bar the input-path row above carries. **Recorded 2026-12-04, controlled-linux `detach_input.minimal`: 68.199 µs p99**, inside the bar. **Diagnostic:** a segment of the keypress-to-glyph moment with the engine reached over a detachable session's socket, never a moment of its own. | pty harness, bench-taps build, detachable session |
| view input path with DVR recording: key decoded → RPC write | p99 ≤ 100 µs **Diagnostic:** a segment of the same keypress-to-glyph moment as echo, with the recording on | pty harness |
| Keypress → cell change end-to-end, steady typing (`echo.view_p99_ms`, `echo.ratio_p50`) | p99 ≤ 8 ms every class; ratio ≤ 1.10× the paired bare-nvim run — **target unmet on every measured class, cause open. This amendment was ratified by the user 2026-08-03 together with the full shortfall ledger (all eleven entries): the ≤ 1.10 target stands as the contract, the gate holds at recorded × measured headroom, and the pinned P4 closure path for the echo ratio entries is input-thread/runtime-loop unification first, incremental rendering second.** All classes gate ratio_p50 until the cause is attributed — **not** "measured-or-better", which this row previously claimed and which is false: the gate enforces `recorded × headroom`. **The headroom was re-derived from measurement on 2026-07-27 and is no longer a constant.** It was `RATIO_HEADROOM = 1.25`, which let `echo.minimal` degrade 25% silently — to 38% above the 1.10 target — without failing. Eight replicates on dev-linux spanning host loads 0.44 to 8.53 put `ratio_p50`'s half-width at **1.70%** and its worst excursion above the recorded value at **2.14%**, so 1.25 was covering a spread twelve times smaller than itself. dev-linux now declares `ratio_p50 = 1.06` in its own `[headroom]` table, gating at **1.242**: it clears the pre-registered 2×-half-width threshold (3.4%) and the worst observation (2.8× margin) while cutting the silent-degradation window from 25% to 6%. 1.25 remains the default for every metric and class whose spread has not been characterised, because guessing tighter than the evidence is how a gate starts failing on weather. The `[[shortfall]]` ledger shares that ceiling rather than pinning the metric at its accepted value: pinning was tried and failed on the first re-run over a 0.35% difference (1.176 measured against 1.172 accepted), because an accepted value is one sample of a noisy statistic and not a constant. Measured-or-better describes only the `--record` ratchet, which runs when someone deliberately re-records, not the gate. That headroom is also ~5× the apparatus's own resolvable effect (the resolution campaign measured ratio_p50 half-width 2.66%), so it was never derived from the measured floor and should be re-derived. The cause is now partly attributed (see the retraction history and the `echo_control` row below), so "until the cause is attributed" names measured work rather than a label. History: the thread-hop explanation adopted at P3 T12 (hops ~100 µs ⇒ floor ≈ 1.19, 1.10 reachable only on bare metal) was **falsified by direct measurement**: the bare-metal M1 Max, whose cross-thread wakes are 3-4× cheaper (1.2 µs vs 4.4 µs), measures a *worse* ratio_p50 than the virtualized host, not a better one, and hops are ~500× too small to account for the view-vs-nvim gap. Do not cite the 1.19 hop floor. Quiet-host figures (mbp load 1.31, Linux calibration 0.9553): mbp 1.337 against Linux 1.199, with recorded baselines 1.3437 and 1.3538 — both figures predate the writer-hop fix, and the dev-macos side has not been re-measured since it (task 21). An earlier mbp reading of 1.576 was taken at host load ~1.8-2.0 and is load-inflated by ~17% against both the recorded baseline and a quiet re-measurement; it should not be quoted, though the inversion it was cited for does persist at quiet load. The presumption that the residual lives in the RPC/UI-protocol process boundary is **falsified**. nvim's own out-of-process UI (`nvim --server <sock> --remote-ui`, an RPC client containing none of this project's code) was measured against bare nvim by the identical paired protocol as the `echo_control` matrix row: it costs **1.015 on minimal and 1.013 on heavy** (dev-linux recorded), against view's 1.354 and 1.244 at the time. **Acting on that attribution then moved the number for the first time in this project's history:** collapsing the runtime-loop-to-writer-thread hop into a guarded inline write took `echo.minimal` to **1.1719** and `echo.heavy` to **1.1838**, with `ratio_p99` reaching **1.0917** and **1.0103** — the heavy fixture's tail is now within 1% of bare nvim. Evidence is a back-to-back A/B whose bare-nvim arm did not move between legs (0.544 → 0.543 ms p50), which is what rules out load compression explaining the change: `.claude/measurements/2026-07-27-collapsing-the-writer-hop.md`. Speaking the protocol out of process costs ~2%; view costs ~22-35%. The confound was checked: `echo/minimal` re-run immediately after the control, on the same host state, returned ratio_p50 1.224 while its bare arm moved 24% in absolute terms, so the ratios are comparable and the control's figure is not load compression. The `echo_path` decomposition then places view's own cost inside a round trip most of which is not view's at all. **Re-measured 2026-07-27** after the writer hop was collapsed (see the input-path row above), on a quiet host, 3000 samples, chain resolved on every one of them, 0 ambiguous wakes, 0 repeated round tags, 3.5% residual: of a 643.5 µs p50 round trip, **366.2 µs is inside the engine** (`rpc-written->redraw-parsed`), **80.0 µs is the OS pty transport ahead of view's boundary**, and **36.2 µs is the terminal and its parser** (`term-written->glyph-seen`). view's own share is **139 µs p50 — 71 on the input path and 68 on the paint path**. The single largest item in it is `key-decoded->loop-wake` at 49.1 µs p50 / 91.0 p99: the mandated input-thread-to-runtime-loop hop, paid at deep-idle depth because a human pauses between keystrokes. Nothing else on either path exceeds 21 µs p50, so there is no hot spot left to delete — the remaining levers are architectural, not tuning ones. **The paint side's 68 µs is now attributed too, and not to instruction count:** the identical frame costs 2.94 µs measured back-to-back and **21.27 µs measured with a 10 ms keystroke gap before it**, a 7.2× difference from idle alone, so the cost is cache and TLB residency and is proportional to memory touched per frame rather than to work done. `view_surface::render` rebuilds a full-screen `Surface` every frame even for a one-cell change, which is a deliberate property of the Elm-style runtime; incremental rendering would cut this and is a design decision, not an optimization. **Consequence for every number in this document sourced from a criterion micro-bench:** those measure the hot state, which the editor never occupies. They are valid as relative regression instruments and understate absolute per-keystroke cost by roughly the factor above. Evidence: `.claude/measurements/2026-07-27-the-paint-path-is-cold-cache-not-instructions.md`. The heavy fixture's decomposition tripped its own repeated-chain-tag guard (2 of 3000) and its per-stage numbers are therefore not quoted. The taps rows put the largest single input-path segment at the pty transport (`pty->key-read`, 78.6 µs p50 / 139.4 µs p99 on dev-linux), which is ahead of that boundary; it is measured, reported every run, and is now explicitly outside the input-path bar (see the row above), but it is paid identically by bare nvim in the same paired run and so cannot explain a *ratio* — the residual remains open. **Adjudication ratified 2026-08-09:** both pinned P4 levers landed and were measured paired -- unification collapsed `key-decoded->loop-wake` 52.4 -> 13.9 µs p50 while moving this ratio only 1.215 -> 1.173 / 1.234 -> 1.193, and incremental rendering moved echo.minimal within noise while putting echo.heavy inside its budget (that shortfall entry is retired) -- leaving echo.minimal at 1.1719 with the residual attributed to `rpc-written->redraw-parsed` (~357 µs p50 of a ~610 µs round trip), which no view-side input or paint lever addresses. The user accepted the residual: the ≤ 1.10 target remains the contract and the gate holds at recorded × headroom, but the pinned closure path is now the speculative-echo invention, which removes the engine round trip from *perceived* echo instead of shrinking view's share of the measured one. When it lands, the speculated path gates on its own metric; this row continues to measure the honest unspeculated round trip. **Measured 2026-09-06 on the `user` seat, dev-linux:** ratio_p50 **1.110** (view p50 0.920 ms against bare nvim's 0.829 ms) with view_p99_ms **1.395 ms** (re-recorded 2026-09-24 at `a836efa`) inside the 8 ms bar, under lazy.nvim, noice and nvim-notify -- so the ratio bar is unmet by 0.9% on the config this row claims, the same residual the bench legs carry reproduced under a real plugin config, and it is ledgered as a `[[shortfall]]` at the recorded value with the bar untouched | pty harness, paired |
| Keypress → cell change, bench fixtures (`echo.minimal`, `echo.heavy`) | **Diagnostic:** the row above read on the two bench legs, at the same bound — p99 ≤ 8 ms; ratio_p50 ≤ 1.10× the paired bare-nvim run. They hold the plugin set constant, which is what makes the felt row's own number attributable and what the `[[shortfall]]` ledger in `crates/view-bench/budgets.toml` is written against; the moment itself is the row above (`echo.view_p99_ms`, `echo.ratio_p50`), measured under a config a person runs, and these legs are never quoted as the claim. | pty harness, paired against bare nvim in the same run, samples interleaved |
| Speculative echo: keypress → predicted glyph visible, RTT hidden (`echo_speculated.speculated_ratio_p50`, `echo_speculated.speculated_paint_p99_ms`) | **ratio_p50 ≤ 1.0× the paired bare-nvim run, dev-linux.** A bar stated before anything measured it, and the only bar this row can honestly carry: at 1.0 view puts the typed glyph on screen exactly as fast as bare nvim does, and predicting the glyph is worth having only below that. A first recording above 1.0 is a shortfall to write down with its cause, never a bound to relax. The row's absolute tail (`speculated_paint_p99_ms`) deliberately carries no budget: nothing here bounds how long a predicted paint may take, and a bound written from the first recording would be a number computed from the measurement it bounds -- the defect that withdrew the input-path row's 232 µs bar and the first-paint row's cold_ms bar. It is recorded as the seed a controlled class would ratchet from. This row does not relax the echo row above it and cannot be read as improving it: that row measures the round trip, this one measures the paint that happens on view's own tick before the round trip finishes, and the two never share a metric name. **Measured 2026-09-06 on the `user` seat, dev-linux:** speculated_ratio_p50 **0.332** (view p50 0.200 ms against the bare nvim paired with it in the same run, 0.603 ms; both engines local on this host, so what the reading shows is the paint view makes on its own tick and not a hidden network round trip -- the injected round trips are the RTT acceptance leg's, `scripts/acceptance/remote-rtt.sh`, four tiers to 300 ms armed on controlled-linux) and speculated_paint_p99_ms **0.318 ms**, so the 1.0 bar is met on the config this row claims; 99.9% of the measured samples were answered by a prediction and the rest timed the engine round trip, which can only understate the row. | pty harness, paired against bare nvim, every sample attributed through the tap channel (a predicted paint and an authoritative one are the same character in the same cell on screen, so the attribution is the only evidence that tells them apart) |
| Sustained scroll, 100k-line file, tier full (`scroll.staleness_p99_ms`, `flood.cadence_p99_ms`) | content staleness p99 ≤ 16 ms (input → corresponding scrolled content on screen). **Measured 2026-09-06 on the `user` seat, dev-linux:** `scroll.staleness_p99_ms` **1.572 ms** against bare nvim's 0.951 ms in the same run, inside the bar; `flood.cadence_p99_ms` **16.914 ms** against bare nvim's 17.480 ms, so the bar is unmet by 0.9 ms and both sides miss the frame, ledgered as a `[[shortfall]]` at the recorded value with the bar untouched. The plugin stack is the smaller part of that gap: the plugin-free leg re-recorded 2026-09-15 reads `flood.cadence_p99_ms` 16.091 ms, and the engine refreshes a terminal buffer on a fixed 10 ms timer (`REFRESH_DELAY`, nvim v0.12.4 `terminal.c:132`), so each side's cadence is that timer plus one redraw and view has nothing to paint until the engine flushes; the residual routes to the pre-v0.1.0 performance session. The paired scroll ratios (1.717 p50, 1.664 p99) and the run's worst no-paint gap (48.9 ms) are recorded on this shared class and not gated. | frame log w/ staleness tags |
| scroll staleness with DVR recording | p99 ≤ 16 ms **Diagnostic:** the scroll moment with every painted frame captured | pty harness |
| Shell painted before content: view's own UI shell visible, engine still loading (`first_paint.shell_visible_cold_ms`) | p99 ≤ 50 ms cold. View-side absolute, deliberately unpaired: view paints this frame *before it has spawned the nvim child at all*, so bare nvim has no counterpart event and any ratio taken here would divide two different things. Boundary: `view_oracle::startup_shell_visible` — the shell frame carries no text at all (a themed statusline bar over an empty grid, and not even that in a session with no cached colorscheme), so it is recognized by its own flush: the caret hidden inside the alternate screen view took to paint it. One predicate, read by both the oracle's ordering assertion and this row rather than each spelling its own. Measured dev-linux p99 **4.08 ms** (20 samples, host load 0.23), 12x under budget **Diagnostic, not a felt moment (2026-09-06):** the shell frame carries no content, so no person waits for *it* -- they wait for the screen they can work in. This row decomposes the felt `startup.settled_ratio_p50` and is never cited as a win in the README or in `docs/performance.md`. | pty harness |
| Content marker on screen: the opened file's first line painted (`first_paint.marker_cold_ms`, `first_paint.marker_ratio_p50`, `first_paint.marker_ratio_p99`) | **p99 ≤ 30 ms cold; ratio_p50 ≤ 0.30× the paired bare-nvim run.** Stated by the user 2026-07-27, closing the gap this row previously carried: a cold-start bar for the event a user actually waits for (their file, visible) is the number the product claim rests on, and it was never the harness author's to invent. **Why 30 and not a rounder number — the reasoning is the bar's whole justification, and a session that finds only the number will widen it:** the regression ratchet never widens a bound, and it already holds this metric above the budget (today the recorded 25.151 ms × the class's measured headroom 2.0 = **50.3 ms**; at the ruling, the then-recorded 26.507 ms × the 1.5 default = 39.8 ms). Any budget above that ceiling is therefore decorative: the ratchet is always the thing that fires first and the budget never is, and a bar that cannot fail is exactly the defect for which `cold_ms` and `ratio_vs_nvim` were withdrawn from this row (see the amendment below) and the 232 µs bar from the input-path row above. 30 ms sits below the ratchet and above the measurement, so it can break. **Neither bound is to be widened to fit the heavy fixture:** `first_paint.heavy` measures 120.5 ms p99 and ratio_p50 0.460, against bare nvim's 199.8 ms p99 on the same paired run — mostly the 14-plugin init the engine child finishes before the file can be on screen — and it is carried as a `[[shortfall]]` in `crates/view-bench/budgets.toml` that may hold or improve but never widen. The ratio bound binds where the absolute cannot: a class whose cold start is slow for reasons outside view still has to show view reaching the file in under a third of bare nvim's time. On the minimal fixture the ratchet is the tighter of the two (recorded 0.135 × `RATIO_HEADROOM` 1.25 = 0.169), which is the intended relationship and not a redundancy — the budget states where the number must be, the ratchet states that it may not get worse than where it is, and whichever is tighter is the one that fires. **Withdrawn 2026-09-06 -- every bare-nvim figure in this row:** the 129.3 ms and 199.8 ms bare-nvim cold starts, the 0.193 / 0.460 ratios, the recorded `marker_ratio_p50` seats (0.135, 0.12916, and the `user` fixture's 0.3387 / 0.4019), and the ratio bound's own ratchet arithmetic that quotes them. All were measured on a harness pty that never answered the DSR the pinned engine's tty startup blocks on (`runtime/lua/vim/_core/defaults.lua`'s `vim.wait(100, ...)`), so the bare-nvim arm of each carries a fixed ~100 ms that view's `--embed` arm never paid. The bounds themselves are untouched -- `p99 <= 30 ms cold` and `ratio_p50 <= 0.30` are promises, not measurements -- and so are the view-side cold absolutes; the ratio seats are removed from all four class baselines and the retake re-earns them under the answering pty. Measured dev-linux p99 24.9 ms against bare nvim's 129.3 ms, ratio 0.193; recorded baseline 26.507 ms and 0.135 **Correction 2026-08-10:** the 26.507 ms / 0.135 pair is a superseded recording from before the ratchet values in this row's opening sentence were re-derived; it is not the current baseline. The tree's current recorded values, matching the opening sentence's 25.151 ms figure, are `marker_cold_ms = 25.150733` and `marker_ratio_p50 = 0.12916062518448798` (`crates/view-bench/baselines/dev-linux.toml`) **The `user` fixture joins this row 2026-08-25:** a login-shaped fixture generated from the compat plugin cache (`task user-fixture`) and first recorded at `marker_cold_ms` **80.512 ms** with `marker_ratio_p50` **0.3387** on dev-linux and **87.563 ms** with **0.4019** on dev-macos, both of them seats rather than bars: each class is shared, so the cold absolute is recorded without being gated, and `crates/view-harness/tests/first_paint_user_gate.rs` reports 0 class baselines gating the cell today. **Measured 2026-09-06, dev-linux retake under the answering pty; `heavy` and `user` re-recorded 2026-09-24 at `a836efa`:** ratio_p50 **1.094** `minimal`, **1.045** `heavy`, **1.042** `user` (p99 1.076 / 0.978 / 1.006), against view's own p50 cold starts of 16.88 / 52.94 / 54.55 ms and bare nvim's 15.43 / 50.64 / 52.36 ms. So `ratio_p50 <= 0.30` is unmet on every fixture, and by an order of magnitude rather than a margin: the pre-fix figures this row withdrew were the unanswered-DSR artifact, not a win view held. What the retake does say is that view trails bare nvim by 4-9% at the median on every paired cold cell -- on `minimal` about 1.4 ms p50, which is the size of the post-VimEnter attach-plus-takeover round trip the late-attach design pays serially, since nvim's own TUI attaches before its init runs. Attribution past that outline is not made here. The bound is unchanged and is not restated by this note: whether 0.30 survives contact with a paired arm that no longer waits on an unanswered query is the user's call. **Diagnostic, not the felt launch (2026-09-06):** one marker line painted under a bench fixture is a decomposition of the launch, not the launch: the screen a person waits for is the settled one the row below measures, under a config they actually run. This row decomposes the felt `startup.settled_ratio_p50` and carries no user-facing claim of its own. | pty harness, paired |
| Launch → the settled screen, real config (`startup.settled_ratio_p50`) | **ratio_p50 ≤ 1.0× the paired bare-nvim run.** The felt moment this row stands for is the whole of a launch: `view ~/.config` until the tree, the tabline and the statusline are on screen and still, against `nvim ~/.config` reaching the same screen, both under a plugin config that reacts to the editor driving it (lazy.nvim, noice, nvim-notify), interleaved spawn-for-spawn on one host in one run. 1.0 is the bar the product claim rests on and not a number computed from a measurement: an embedded engine that starts its own startup before any UI attaches pays nothing for the embedding, so anything above 1.0 is a cost view added. The `first_paint` rows above measure an earlier boundary (view's own chrome, and the opened buffer's first line) and neither is this one. **Measured 2026-09-06, dev-linux `startup.minimal` retake under the answering pty:** settled_ratio_p50 **1.096** (view p50 16.06 ms against bare nvim's 14.66 ms), so the 1.0 bar is unmet by 9.6%, while the diagnostic that decomposes it -- `server_delta_ms` **0.682**, the row below -- sits far inside its own 5 ms bound, so the cost is not the engine's own startup. Same outline as the first-paint row above: the ~1.4 ms is the size of the serial post-VimEnter attach-plus-takeover round trip. The bar is untouched and awaits the user's ruling. **Reseated 2026-09-06 onto the `user` fixture:** the row's felt statement names a real plugin config and its matrix seat was the plugin-free `minimal` one, which is the mismatch this row exists to refuse. The felt cell is measured on the login-shaped fixture (`task user-fixture`); `startup.minimal` stays as a report-only diagnostic and the 1.096 above is that minimal seat's reading, not this cell's. **Measured 2026-09-06 on the `user` seat, dev-linux:** settled_ratio_p50 **1.090** -- view reaches the settled screen at a p50 of 56.031 ms against bare nvim's 51.415 ms, both under lazy.nvim, noice and nvim-notify in one interleaved run -- so the 1.0 bar is unmet by 9.0% on the config this row claims, and the decomposing `server_delta_ms` reads -0.076 ms on the same run, which puts the cost outside the engine's own startup. Ledgered as a `[[shortfall]]` at the recorded value; the bar is untouched. **Re-measured 2026-09-15 on the `user` seat, dev-linux, after the parked attach was fixed:** settled_ratio_p50 **1.0287** -- view reaches the settled screen at a p50 of 53.929 ms against bare nvim's 52.422 ms, 1000 samples interleaved under the same stack -- so the 1.0 bar is unmet by 2.9% where it was unmet by 9.0%. What closed the gap: view's attach and takeover used to sit parked behind the view_vim_enter reply until nvim had drawn the screen once, and everything that draw had painted was then re-rendered; the startup chunk now pumps the loop until the attach lands, so the UI is in force before startup draws (823b76c, d4272a3, cc71a4d, 818ec3f, 9e7a0d0, b880b9b). What remains is the attach's own full-screen redraw travelling over RPC and being re-rendered by view, plus the attach-and-takeover round trip the pump runs inside `VimEnter`; the `[[shortfall]]` is re-seated at the recorded value and the residual is routed to the pre-v0.1.0 performance-and-stability session. The bar is untouched. | pty harness, paired |
| Embedded engine startup cost (`startup.server_delta_ms`) | **≤ 5 ms on a controlled class.** Diagnostic only: `NVIM STARTED` under view minus `NVIM STARTED` under nvim's own TUI, from `--startuptime` on both sides of the same interleaved run under the same config. It decomposes the settled-screen row above (`startup.settled_ratio_p50`) and carries no claim of its own — the settled screen can never be faster than the server that draws it, so a regression inside the engine's startup (a surface externalized before the config is sourced, a hook that makes a plugin do more work) reads here first. Signed: an embedding that costs the engine nothing sits at or below zero. **Re-seated 2026-09-15, dev-linux `startup.user`: 1.637 ms**, from a seat just below zero. The move is the settled-screen fix above, not a regression inside the engine's startup: view's attach is now awaited inside `VimEnter`, which is inside the interval this row measures -- nvim's own init to the view_vim_enter reply -- so work that used to land after the reply is counted here instead of after it. The ratchet reads this metric on a shared class (it is in none of the exemption families), and the measured value breached the bar the near-zero seat implied while staying far inside the 5 ms bound, so the re-seat is a hand edit with this mechanism as its grounds rather than a ratchet write. **Re-seated 2026-09-25, dev-linux `startup.user`: 1.244 ms, `startup.minimal`: 0.515 ms**, recorded at 44481fa. The 2026-09-15 rise was attributed by `--startuptime` to the `VimEnter autocommands` line: leader-chord registration and the branch's `git rev-parse` ran inside the awaited attach. Both now run after the view_vim_enter reply (fc8834a, 186f2b2, 44481fa), so the interval this row measures carries only the attach itself. **Amended 2026-09-30:** on a shared class this row is recorded and never gated; it gates on a controlled class. The difference of two cold spawns scales with the runner's boot the way each side's own absolute does: gh-linux read 0.349 ms, 2.142 ms and 3.275 ms across three boots (runs 35492734666, 36665386464, 36684414154) with no startup code between the last two, while the bare engine's own launch median moved from 72.3 ms to 81.2 ms. | pty harness, paired |
| Reattach → the settled screen, real config (`reattach.settled_ratio_p50`) | **ratio_p50 ≤ 1.0× the paired bare-nvim run.** The felt moment is coming back to a session left running: `view --connect` until the screen it left is showing again, paired with `nvim --remote-ui` against a headless server on the same config, launch for launch in the same run. **Measured 2026-12-04, dev-linux `reattach.user`:** settled_ratio_p50 **4.533** (view p50 19.136 ms against the paired client's 4.222 ms, 1000 samples), so the 1.0 bar is unmet. Most of the gap is the single-grid pass: a throwaway UI attach one row taller on a second connection, which makes the server send every window whole, and the second relayout view's own attach then causes. Ledgered as a `[[shortfall]]` at the recorded value and routed to the pre-v0.1.0 performance-and-stability session; the bar is untouched. The cell is withdrawn on dev-macos, gh-linux and gh-macos until a record run seats it. | pty harness, paired |
| Picker match: keystroke → first results painted, 100k resident entries (`picker.match_paint_p99_ms`) | ≤ 16 ms | bench suite |
| Picker scan: 1M-file tree (`picker.first_page_p99_ms`) | streaming (results while scanning, never scan-then-show); first page ≤ 100 ms warm-cache | bench suite |
| Agent list: leader aa → the list of agents on screen, one agent running and one waiting (`fleet.open_paint_p99_ms`) | ≤ 16 ms, controlled-linux. | bench suite, two stub agents |
| view-side memory (PSS), 10 buffers, post-workload | ≤ 150 MB **Resource:** a footprint, never a speed -- this row is never stated as a win over anything, and view embeds an engine it can never be smaller than. | bench suite |
| Remote editing: view's own local footprint once the engine runs remotely | ~~≤ 6 MB PSS, dev-linux — headroom over the recorded 4.962 MB `memory.minimal` local-spawn figure this class inherits from~~: moving the engine off-host must not grow view's own process footprint, since view holds no more buffer state when the engine is remote than when it is local (local footprint must not grow when the engine moves remote). Measured by the `remote_memory` row against the same 10-buffer workload `memory.minimal` uses, `--remote`-armed over the committed stub-ssh double in CI (`view_oracle::remote`) with an opt-in real-SSH leg for local/acceptance runs (`VIEW_REMOTE_TEST_HOST`). **Correction 2026-08-17:** the struck 6 MB bar is withdrawn. It gated dev-linux, a shared class the spec budget gate never actually attests on (`bin/bench.rs` loads the budget table only for a `controlled-` class), so the row was dead by construction, and separately it bounded a settled-process absolute that a within-window headroom sidecar cannot hold fixed against the host's own ambient memory regime: one unchanged binary pair swung `pss_mb` +/-20% across days on shared dev-linux with nothing about view changing. A single window put the paired remote-vs-local ratio at a +1.2% delta — `remote_memory.pss_mb`'s `[headroom]` entry in `baselines/dev-linux.headroom.toml` (recorded 2026-08-16) put `remote_memory/minimal`'s 9-draw median PSS at 3.734 MB against `memory/minimal`'s own paired-window median of 3.6885 MB, both solo, non-co-resident spawns. Whether that delta also holds across the regime itself, not just within one window, is a separate claim tracked in `.claude/plans/2026-08-09-p5_5-remote.md:405-413` (the ±20% across-day host-regime envelope and a +1.23% paired delta landing inside it) — so that ratio, not either absolute, is now the bound: **`remote_local_ratio` (remote-leg absolute / local-leg absolute, `view_bench::scenarios::remote_memory::run_paired`) ≤ 1.10, a ratio of two footprints, every class.** Both absolutes are still measured and recorded every run, for reference, record-only on a shared class the same way a tail statistic already is (`view_harness::baselines::gate_headroom`) and gated on a controlled one. 1.10 is a promise stated before any controlled class has measured this cell, in the same spirit as the input-path row's original 100 µs bar and the echo row's 1.10 ratio bar, not a number computed from a recording **Resource:** the same, expressed as a ratio of view's own local footprint against itself. | bench suite (`remote_memory` row, pty) |
| Redraw under engine event burst (plugin storm, `:terminal` flood) | UI thread never blocks; coalesced paint stays inside the staleness budget | design invariant + test |
| Engine supervision: time to notice a read-side hang (`supervision.wedge_detect_p99_ms`) | p99 ≤ 12500 ms, from the engine entering a synchronous Lua loop to the banner naming the wedge being on screen. The number is the heartbeat's own arithmetic plus what reading the result costs, not a chosen target: `HEARTBEAT_WEDGE_THRESHOLD` (10 s) plus one `HEARTBEAT_PROBE_INTERVAL` (2 s) is the 12000 ms `view_oracle::hang::DETECTION_BOUND` computes, because the last probe an engine can answer is the one fired just before it stops serving, and the further 500 ms is that module's `OBSERVATION_SLACK` -- the identical allowance its `detection_deadline()` adds where the oracle asserts this same quantity, needed here for the same reason: the bench covers the probe interval with its samples rather than repeating one offset into it, so the measured p99 is the top of that cover and reaches the bound whenever a sample lands just past a tick, and a bound reached rather than approached fails honest measurements if it allows nothing for the frame that paints the banner and the poll that reads it. A read-side hang is the one failure no redraw traffic can reveal — the connection stays open and view's output is drained — so this row is what stands behind the claim that a misbehaving plugin cannot silently take the editor down. Its paired quantity, how long a replacement takes to paint a swap-recovered buffer (`restart_rehydrate_p99_ms`), is recorded by the same row and bounded by no promise here yet: the first recording seeds the baseline a controlled class would ratchet from (a tail is recorded and not gated on a shared one), and a bound derived from that recording would be one no measurement could fail | bench suite (`supervision` row, pty) |

Budgets are targets until first measured; once measured, the measured-or-better
value becomes the regression baseline. **Gating is paired, not absolute:** every
bench run measures view and bare nvim in the same run on the same runner and
same resolved config, per-sample interleaved. The gated statistics are
class-dependent (amended at P3 T10 from measured evidence — median ratios were
stable within 7 % across load regimes whose tails swung 300-fold):

- **Every class** gates the view/nvim ratio_p50 (median-of-trials) AND a
  view-side absolute p99 bar within the row's budget — no row ships without a
  gated tail statistic.
- **Controlled classes** (dedicated runner) additionally gate ratio_p99 and
  the p99 of per-sample paired deltas.
- **Shared/dev classes** record those tail metrics with measured noise floors
  instead of gating them — gating on ambient noise is a false bar.

  **Amendment 2026-08-10, attestation split:** the bullet above this one ("no row ships without a gated tail statistic") predates the ruling that budgets attest on controlled classes only; a shared-host leg is a regression tripwire, and its cold absolutes and tails are recorded, not gated. That "Every class" bullet is read narrowly from here forward: it names the statistics every class *reports*, not a promise every class *gates* them -- the very next bullet already carves shared/dev classes out of gating, and this amendment resolves the surface tension between the two by naming it. Recorded-not-gated tails on a shared class, e.g. the dev-macos picker cell recorded at `885871d`, are conformant under the split. Ruling: `.claude/measurements/2026-08-08-measurement-layer-rulings.md`, section 2 ("Single-shot gating cannot resolve <25% regressions on that cell -- RULED 2026-08-09: option (c)"): "This matches the attestation split already in force -- shared classes are regression tripwires; budgets attest on controlled classes."
- `--gate` verifies its own precondition: a null-pair calibration (engine vs
  engine, interleaved) must sit inside a measured floor of 1.0, else the gate
  refuses and names the noise. A gate result is trustworthy by construction,
  never by hoping the host was quiet.

**Amendment 2026-07-26, first-paint split. Ratified by the user 2026-08-03:
the 2026-07-27 budget ruling (marker p99 ≤ 30 ms, ratio_p50 ≤ 0.30 of the
paired bare-nvim run) already
presupposed this split, and the user confirmed the amendment itself when that
was surfaced.** The single first-paint row above was one budget over two
different events, and the harness measured a third. The recorded metrics
`cold_ms` (dev-linux 3.583243, dev-macos 8.60825) and `ratio_vs_nvim`
(0.019123, 0.036566) were taken with an "any cell has ink" boundary, which
`crates/view-bench/src/boundaries.rs` documents in its own source as the wrong
predicate for a paired spawn: view satisfies it with pre-attach chrome while
bare nvim satisfies it with its buffer window. Both keys are withdrawn rather
than carried forward under a new name; the shell quantity is re-measured
against the placeholder text itself, and the content quantity is new. The
re-measured shell p99 (4.08 ms) agrees with the withdrawn `cold_ms` (3.58 ms)
closely enough to show the old number was not grossly contaminated by the
per-spawn socket collision fixed the same day, but it was never the paired
quantity its `ratio_vs_nvim` sibling claimed.

A dedicated bench runner is required before publishing absolute numbers.
Published comparisons: view vs bare nvim vs an nvim+LazyVim-style stack, same
machine, same config — and the picker comparison names the real incumbent:
telescope **with fzf-native**, not unaccelerated Lua.

### 3.2 The felt wins (why this is uv-over-poetry noticeable)

- **Instant shell:** view paints its UI shell before `init.lua` finishes;
  nvim's terminal is blocked until init completes. Cold start *feels* instant
  even with a heavy config.
- **UI never janks on plugin Lua:** rendering and native features live in Rust
  threads; a busy engine shows honest progress instead of freezing the frame.
- **Native picker/tree/statusline:** Rust + nucleo for the most-felt
  interactions in an editing session — benchmarked against the strongest
  incumbent (telescope + fzf-native), not a Lua strawman.
- **Flicker-free:** synchronized output + damage diffing; no partial paints,
  no "Press ENTER".

### 3.3 Design rules (enforced in review + audits)

- Hot paths (key dispatch, grid diff, paint) are allocation-free after warmup;
  `#[deny]`-level clippy perf lints; criterion micro-benches per hot path.
- The paint loop never awaits RPC. Engine I/O and input run on dedicated
  blocking threads feeding `Msg`s through a bounded channel into one
  synchronous event loop; AI sessions (P5) run async inside view-ai only,
  bridged at the crate boundary.
- Grid state uses double-buffered damage diffing; only dirty cells are encoded;
  output batched inside synchronized-update brackets.
- A standing `perf-audit` task (Taskfile) runs the bench suite and diffs
  against the recorded baseline; run before every release and after every
  strangled subsystem.

### 3.4 Measurement definitions (reproducibility contract)

Every §3.1 row is measured under a written procedure two engineers can run
independently and get the same number:

- Event boundaries: "key at pty" = byte written to the pty master by the
  harness; "terminal write" = first byte of the corresponding output flush;
  "cell change" = first vt100-parsed frame where the target cell differs.
- Environment: hermetic HOME with pinned fixture configs, fixed TERM and grid
  size (120×40); warm page cache unless the row says cold. Cold = fresh
  process, dropped caches, untouched fixture.
- Sampling: ≥ 1,000 samples after ≥ 100-sample warmup; report p50/p99/max;
  paired rows interleave view/nvim samples within one run.
- Memory is measured per-platform under its platform's own metric name, after
  the standard workload script, never peak RSS: Linux rows record `pss_mb`
  (smaps_rollup); macOS rows record `phys_footprint_mb` — the kernel's
  phys_footprint ledger, read through whichever accessor is available for the
  measured process (`proc_pid_rusage`'s `ri_phys_footprint` for a child, since
  `task_for_pid` on another process returns KERN_FAILURE unprivileged; verified
  bit-identical to `task_info(TASK_VM_INFO).phys_footprint` across 70 paired
  samples including cross-process) — baselined separately; the two platforms'
  metrics are related but not the same
  quantity, and pretending one is the other would make cross-platform numbers
  lie. Windows measurements run over ConPTY and gate that platform (§14).
- The baseline file records machine class; baselines are per-machine-class
  and per-platform.

### 3.5 Product success metrics

The product claims get falsifiable measures too, from dogfooding and tagged
issue triage:

- **Migration friction:** fraction of trial sessions reaching daily-driver
  with zero config edits — any required edit is a bug by definition.
- **Trust:** fraction of first-hour breakages triaging to view vs
  config/engine (triage flow, §12); view-caused must trend to zero before
  v0.1.
- **Noticeability:** paired-session A/B (same task, view vs nvim) — the
  uv-over-poetry bar is unprompted positive mention, logged per phase in the
  dogfooding journal.

---

## 4. Architecture

Cargo workspace. Frontend-agnostic core: nothing below `view-tui` may depend on
ratatui, crossterm, or any terminal type.

```
view/
├── Cargo.toml                 workspace
├── Taskfile.yml               build/fmt/lint/test/bench/commit/audit targets
├── crates/
│   ├── view-core/             Elm heart: Model, Msg, update() → (Model, Vec<Effect>)
│   │                          Pure. No I/O, no tokio, no rendering deps. §6
│   ├── view-engine/           nvim lifecycle + msgpack-RPC client (own, thin).
│   │                          UI events → Msg; Effect::Rpc → calls. §5
│   ├── view-surface/          Surface: render model (grids, overlays, chrome
│   │                          semantics) = render(&Model). Frontend-free. §7
│   ├── view-native/           picker, file tree, statusline, notifications,
│   │                          palette — each a Model/Msg/update sub-component. §9
│   ├── view-ai/               ACP agent client + agent panel + diff review. §10
│   ├── view-tui/              ratatui/crossterm frontend: paints Surface, reads
│   │                          input, tier detection, panic-safe terminal guard. §7
│   ├── view-oracle/           differential harness vs headless nvim (dev-dep). §13
│   ├── view-bench/            criterion + pty end-to-end latency suite. §13.4
│   ├── view-proc/             leaf: the spawn that ties a long-lived child to
│   │                          this process's life (PR_SET_PDEATHSIG on Linux)
│   └── view/                  bin: clap CLI, config, wiring, doctor
```

Dependency rules (audit-enforced, cfgd-style):
- `view-core` depends on nothing in-workspace; std + small pure crates only.
- `view-proc` depends on nothing in-workspace either, and only the crates
  that spawn a process may depend on it: it sits below every rule here, so a
  crate reaching another through it would launder the direction.
- `view-surface` depends only on `view-core`.
- `view-native` and `view-ai` depend on core (+surface for overlay types);
  never on engine or tui — effects are data, the runtime executes them.
- Only `view-engine` speaks RPC; only `view-tui` touches the terminal.
- No `unwrap`/`expect`/`panic!` in lib crates; typed errors per crate
  (`thiserror`); the bin crate renders them.

---

## 5. Engine seam

### 5.1 Process & lifecycle

- Spawn `nvim --embed` (bundled binary by default, §16) — **not**
  `--headless`, which lets startup race the attach. Plain `--embed` waits for
  `nvim_ui_attach` before sourcing the user's config (ui-startup,
  starting.txt), so `&columns`/`&lines`, `UIEnter`-gated lazy loading, and
  early blocking prompts (swapfile ATTENTION, `:confirm` during init) behave
  exactly as in bare nvim. view attaches immediately; config sources with the
  UI already live.
- Attach requesting `ext_linegrid` unconditionally, plus
  `ext_cmdline`/`ext_popupmenu` with `palette`, `ext_messages` with
  `notifications` and `ext_tabline` with `tabline` (off by default) — the
  set follows the `[native]` switches, read before attach (§5.5), plus `ext_multigrid` (P6, §17): view composites nvim's
  windows itself by default. `[engine] single_grid = true` (or
  `--single-grid`) drops `ext_multigrid` and falls back to nvim drawing one
  grid, the escape hatch for a plugin that misbehaves under the protocol;
  both modes are oracle-covered from P3 on. (Multigrid is the protocol's
  roughest corner; upstream PR #32691 makes multigrid the internal default
  — each engine-pin bump re-evaluates the `single_grid` knob's lifespan,
  and `doctor` recognizes multigrid-shaped failures and suggests the knob.)
- Detach is a third deliberate state beside death and quit: it is never
  counted toward the restart budget, and a detachable session that dies is
  respawned under its name. A `:restart` is read from the exit the engine
  announces (`v:exitreason`), so one nvim refused colours no later leave.
- Supervision: an engine death (any exit nvim never announced — a signal, a
  crash that manages a clean exit status, a reader that stopped for its own
  reason) → view keeps the last Surface painted, offers one-key restart, and
  swapfiles make that restart non-destructive (with swapfiles off, the
  restart's notice names each buffer it reopened from disk and says that
  swapfile on in the config keeps unsaved changes through a restart); an
  engine told to exit (`:q`,
  `:cq`) announces its own departure over view's bridge before the channel
  closes, and that announcement — never the exit status, which carries no
  intent at all on Windows — is what ends the session with nvim's own status
  instead of respawning the editor a user had just closed. RPC calls carry
  timeouts; a hung engine (blocked synchronous Lua) yields an honest "engine
  busy" indicator with interrupt/restart affordances — the UI thread never
  blocks.
- Version handshake at attach: `nvim_get_api_info`; mismatch against the tested
  pin → doctor-grade warning, never a hard failure.
- **Clipboard:** an embedded engine has no TUI, hence no built-in OSC52 path —
  `"+y` breaking is a first-five-minutes bug. Unless the user's config sets
  `g:clipboard` (user's wins, precedence documented), view injects a provider
  that rpcrequests view: system clipboard natively, OSC52 emitted by view
  when remote (SSH/container) — clipboard works identically local and remote.

### 5.4 Config discovery & side-by-side operation

- The embedded engine inherits the environment and resolves config exactly as
  bare nvim: `$XDG_CONFIG_HOME/nvim` (`~/.config/nvim`), same runtimepath, same
  plugin state dirs. `view .` and `nvim .` run the identical setup with zero
  migration actions — this IS the compat contract, stated positively.
- `NVIM_APPNAME` passthrough (`view --appname foo` / `[engine] appname`) for
  users who want an isolated profile; never required.
- Side-by-side is a supported workflow, not an accident: both editors may run
  concurrently against the same config (normal nvim swapfile semantics apply
  to shared files; view adds no locking of its own). `view doctor` prints the
  resolved config path, engine version, and appname so users can confirm both
  processes see the same world.
- The side-by-side comparison is also the benchmark method: §13.4 runs its
  latency/startup measurements against bare nvim on the *same resolved
  config*, including a real-world heavy config fixture — not just minimal
  synthetic configs.

### 5.5 Config reconciliation (the seam between "your config" and "our UI")

Compat has three classes; only the first is "by construction":

| Class | Examples | Policy |
|---|---|---|
| Semantic (no UI ownership) | treesitter, LSP servers, cmp sources, surround, gitsigns data | By construction; compat suite covers it |
| UI-adjacent (draw inside the grid, own no surface view owns) | telescope, which-key, floating plugins | Coexist untouched; non-colliding mappings keep working |
| UI-owning (occupy a surface view renders natively) | lualine/`statusline` setters, noice, nvim-notify, tree sidebars (nvim-tree, neo-tree) | **Native wins by default** — view supersedes the overlapping surface at runtime; per-feature opt-out returns it |

- **Supersession is runtime-only and reversible.** Applied
  post-`VimEnter`, only while the native feature is enabled: statusline →
  `laststatus=0` under `[ui] panes = "nvim"` (lualine still loads; its
  surface goes unused);
  notifications → `vim.notify` re-pointed at the engine default, held
  against a plugin re-patching it later, so messages flow through
  `ext_messages` into view's toasts; tree/picker → view claims its
  default keys (§5.3). **Nothing in the user's config files is ever
  edited, and nothing needs to be removed or disabled in `init.lua` for
  native features to win.** Superseded plugins keep loading; their cost
  is memory, not conflict.
- **A hold the look needs is kept whatever the feature switch says
  (amended 2026-09-23, tiled UI).** Under `[ui] panes = "tiles"` view
  holds `laststatus = 2` whether `[native] statusline` is on or off.
  Every window then has a status row, and view paints each tile's frame
  edge over it; the tile geometry counts that row as the bottom of the
  frame, so a user's `laststatus` of 0, 1 or 3 would leave some tiles a
  row shorter at the bottom than the gap around them. The hold is keyed
  on the look: `statusline = false` empties the status segments in the
  frame edges and leaves the hold standing, and only a switch to
  `panes = "nvim"` hands the user's own `laststatus` back (restored from
  the value nvim held before the takeover). `docs/surface-ownership.md`
  and `docs/tiled-ui.md` carry the user-facing statement.
- **Externalization follows the `[native]` switches (amended 2026-08-21,
  C2; tab line amended 2026-09-04).** The `ext_*` set view requests at
  `nvim_ui_attach` is not a constant: `ext_cmdline`/`ext_popupmenu` are
  attached only with `palette` enabled, `ext_messages` only with
  `notifications` enabled, and `ext_tabline` only with `tabline`
  enabled — a feature that ships **off**, so nvim draws the user's own
  `tabline` (and whatever bufferline plugin sets it) into grid 1 and the
  compositor paints that row like any other. `ext_linegrid` is
  unconditional (it is the grid protocol, not a surface). Each surface
  names the switch its attach is gated on in the surface matrix rather
  than leaving it implicit. This is what makes "disabling
  returns that surface to the user's plugins" (§9) literally true: a
  plugin that inspects the attached UI's `ext_*` flags and refuses to run
  sees a UI it supports, and the user's config runs unchanged. Reading
  `[native]` therefore happens before attach, not after it. The opt-out
  has to be view's, because it cannot be the plugin's: noice raises one
  ERROR per externalized ext from a health check that `setup()` runs
  *before* it parses the user's options (in the pinned `lua/noice/init.lua`), and
  that check's ext loop is unconditional, so no noice option can suppress
  a first launch's errors (upstream `folke/noice.nvim#1137`, unfixed).
- **Surface-ownership conflicts are detected, not left to the user.** The
  set view claims is fixed and small, so the conflict *class* is
  detectable generically even for plugins nobody has tested: a floating
  window whose geometry lands on a surface view owns (the cmdline row,
  the message area) is claiming that surface, whatever plugin opened it.
  On detection view says one thing, naming the surface, the plugin as far
  as the window identifies it, and the exact line that resolves it —
  never a second, silently overlapping chrome. **The default first launch
  is where this contract is worth the most.** view's defaults keep the
  surfaces, so a config carrying a plugin that refuses to coexist with
  them starts with a real conflict, and that conflict is view's to
  explain: a first launch that hits a surface conflict shows **one**
  notice per claiming plugin, naming the surfaces it took and carrying
  the `native.<feature> = false` lines that yield them. It stands until
  the user takes it down — the conflict is true until the remedy is
  applied and view restarts, so nothing retires it on a timer. Any key,
  click or paste —
  `<Esc>` included — clears it once it has stood at least as long as an
  ordinary transient toast, so the keystroke already in flight when it
  appeared leaves it standing (amended 2026-09-15: the notice answered to
  nothing but `d` in the notification history, and a dogfood session
  carried it top-right from launch to exit). Amended 2026-09-25: the
  first-launch notice is per config file. The first launch under a config
  file shows one box for every channel that config writes on a surface view
  draws, and later launches under the same file record the finding to the
  notification history alone, with the value the channel held.
  Amended again 2026-09-25: the same box also lists the features view
  draws and the keys of the user's it maps, each once per config file, and
  names each channel by the option alone. It stands until the user acts
  only while it names a held channel; a box that lists only features and
  keys times out like a transient toast.
  Its text stays in the notification history (§9), which is where the
  notice itself points. The plugin's own startup complaints are the same finding
  in the plugin's voice, so they are recorded to the notification history
  rather than stacked as toasts beside it, and the notice says where they
  are. Nothing is discarded and the history is one key away — what a
  first launch must never be is a wall of somebody else's errors with no
  remedy in any of them. Per-surface policy is
  recorded in the surface-ownership matrix (`docs/surface-ownership.md`),
  which names, for each surface view draws, the Neovim channels that can
  draw it (a held option and its scope, an `ext_*` attach, a replaced
  runtime function, a float over the region), view's policy (own / yield),
  and the compat scenario that proves that policy. Ownership is decided by
  the channel a holder writes and never by the holder's name: no plugin,
  module or filetype identity appears in the ownership code (user ruling
  2026-09-19), so a plugin released tomorrow is handled by the channel it
  draws through. A surface with no proving scenario is a coverage gap the
  matrix shows rather than hides.
- `doctor` lists every active supersession and the exact `[native]` key that
  reverses it. Overrides are per-feature (`picker = false` keeps your
  telescope; everything else stays native) — never all-or-nothing.
- Every UI-owning plugin in the §13.3 matrix is asserted in all four
  states: **unaccommodated** (the plugin's own default/documented config,
  with no fixture adjustment of any kind), superseded (default),
  deferred (`feature = false` with the plugin present), and
  native-without-plugin. Amended 2026-08-21 (C3): three states all ran
  configs already adjusted for view, which is the inverse of the compat
  contract.

### 5.6 CLI & process surface

- Engine-passthrough args work verbatim: `+42`, `-c`/`+cmd`, `-d`, `-R`,
  `-o/-O/-p`, `-u`. `view --clean` is the triage tool: bundled engine, no
  user config, native defaults — one command answers "view bug or config
  bug" (§12).
- `ls | view -`: RPC occupies the embed channel's stdin, so piped input
  attaches via the documented `stdin_fd` mechanism at `nvim_ui_attach` —
  behaves exactly like `ls | nvim -`.
- Exit codes propagate: `:cq[uit] N` exits view with N (git mergetool and
  `GIT_EDITOR=view` abort flows depend on it).
- Remote editing is v0.1 core (§9 invented capabilities, ruled 2026-08-05):
  the engine spawns over SSH while paint and input stay local.
- Detachable sessions (plans/2026-10-03-s5-reattach.md, charter C1). Opt in
  with `view --detachable`, `view --session NAME`, `[engine] detachable` or
  `VIEW_ENGINE_DETACHABLE`. The session's nvim runs `--listen` on
  `${XDG_STATE_HOME:-~/.local/state}/view/sessions/<name>.sock` (directory
  0700, no TCP listener), beside a pid file the server writes itself and a
  lock view holds while it starts one. The state home is used because a
  runtime directory is removed when the user's last login ends.
  `:View session detach`, `:detach` and a lost terminal leave the server
  running; `view --connect [NAME|PATH|HOST:NAME]` reattaches, several views
  may share one session, `view --list [HOST]` shows sessions with their
  unsaved counts and `view --kill NAME [--force]` stops one (unforced never
  signals; forced signals only the process the kernel names as the socket's
  listener). On a remote host (`view --remote HOST[:PATH] --session NAME`)
  the server is started by one ssh command and reached through an
  `ssh -N -L` forward tied to view; a dropped forward reconnects to the same
  far editor, and the far host is never signalled from the local side
  except by a confirmed forced kill. Unix only.

### 5.2 RPC client (own, thin — decided)

Hand-rolled msgpack-RPC on `rmpv` + blocking std threads (~1–2k lines): a
reader thread and a writer thread own the pipe ends; request/response
correlation under a shared closed-flag lock; callers enqueue writes and never
touch the pipe. No async runtime: the seam's concurrency is two threads and
channels, proven against reproduced hang schedules. Flow control is
asymmetric by design — nvim's stdout is one ordered stream, so a response can
sit behind a redraw flood: the reader thread therefore *never blocks*. Responses are correlated in
the reader before any queueing; redraw notifications coalesce into a
compacting damage-merge structure (latest-wins per region); only
non-coalescible events use the bounded `Msg` channel. This is what keeps
"plugin storm" load from starving RPC responses into false engine-busy
verdicts.
Rationale: `nvim-rs` is LGPL-3.0 (static-link friction for a flagship OSS
binary) and API-unstable; the protocol is small, stable, and this seam is
exactly what the strangler instruments. Runner-up recorded in §18.

### 5.3 Input routing

```
Focus::Engine        → every key encoded and forwarded to nvim untouched.
Focus::Native(id)    → the focused overlay's update() consumes input;
                       Esc (or overlay-defined) returns Focus::Engine.
```

- **Mapping registration (native wins, never silently):** native-feature
  entry points are real nvim mappings (`<leader>ff` → `rpcnotify` back to
  view) so user remaps, which-key, and plugin introspection all see them.
  They register *after* the user's config has sourced (blocking `VimEnter`
  rpcrequest) so `mapleader` is the user's. For each **enabled** native
  feature, view's default keys are claimed even if the user's config mapped
  them (`maparg()` checked first, every supersession reported: first-run
  toast + `doctor`, with the exact `[native]` key to flip). Setting that
  feature `false` restores the user's mapping untouched — per-feature, never
  all-or-nothing. Non-colliding user mappings are never touched, and every
  native feature is also reachable via an unconditional `:View` command
  (`:View pick files`). The full default map set lives in one table in the
  docs.
- **Mouse:** terminal mouse events translate to `nvim_input_mouse` with
  per-grid coordinate translation under multigrid, after overlay hit-testing
  — clicks/wheel route to the topmost native overlay under the pointer,
  otherwise to the engine. `mouse_on`/`mouse_off` events gate whether view
  captures mouse reporting at all; with `'mouse'` off, the terminal's native
  selection is left alone.
- **Paste:** view-tui owns bracketed paste. Engine-focused pastes stream via
  `nvim_paste` — never replayed as keystrokes (no mid-paste mappings, no
  autoindent mangling, one undo unit). Native-focused pastes insert directly
  into the overlay's input.

---

## 6. Elm core

```rust
// view-core, shape (illustrative, not final signatures)
pub struct Model {
    pub engine: EngineModel,      // grids, cursor, mode, cmdline, messages, tabs
    pub native: NativeModel,      // picker, tree, statusline, notifications
    pub ai: AiModel,              // agent sessions, panel, pending diffs
    pub focus: Focus,
    pub tier: Tier,
}

pub enum Msg {
    Key(KeyEvent),
    Ui(UiEvent),                  // decoded nvim ext_* events
    Native(NativeMsg),
    Ai(AiMsg),
    EngineDown(ExitInfo),
    Tick(Instant),
}

pub enum Effect {
    Rpc(RpcCall),                 // the ONLY path that can change buffers
    SpawnAgent(AgentCmd),
    Fs(FsRequest),                // read-only (scans for picker/tree)
    Timer(Duration, TimerId),
    Quit,
}

pub fn update(model: &mut Model, msg: Msg) -> Vec<Effect>;
```

`update()` is pure and synchronous; all effects are data executed by the
runtime (engine/tui/ai tasks), whose results re-enter as `Msg`s. This is what
makes the core headless-testable and the oracle cheap.

---

## 7. Surface & rendering

- `Surface = render(&Model)`: a tree of positioned layers — engine grids,
  native overlays (picker, tree, palette, toasts, AI panel), statusline —
  with z-order, borders, padding, and style refs into one theme table.
- `view-tui` diffs consecutive Surfaces into minimal terminal ops, batched
  inside synchronized-update brackets (BSU/ESU). Damage tracking is
  view-side; ratatui's buffer diff is the last-mile backstop.
- **Theme:** one design system. Defaults derive from the engine's *live*
  highlight state — the `default_colors_set`/`hl_attr_define` event stream,
  not a one-shot query — and re-derive on `ColorScheme` via an
  autocmd→rpcnotify bridge (the same bridge the statusline's diagnostics and
  git segments use). The last derived theme is cached keyed by config path
  and used for first paint, so cold start opens in *your* colors with no
  theme flash. Native elements share border style, padding scale, and accent
  palette. Overridable in `view.toml`.
- **Cursor:** `mode_info_set` drives per-mode cursor shape (translated to
  DECSCUSR), and the real terminal cursor is positioned at the logical
  cursor — required for IME preedit placement and screen readers, not
  cosmetics.
- **Terminal capability tiers** (derived from the capability register
  below, never from a tier guess; tmux and SSH are first-class detection
  cases — query through rather than trusting `TERM=screen-256color` or a
  forwarded environment variable, with `doctor` guidance on tmux
  `allow-passthrough`; overridable via `--tier`/`[ui] tier`):

| Tier | Assumes | Experience |
|---|---|---|
| `full` | kitty/ghostty/wezterm-class: synchronized output, truecolor, undercurl, kitty keyboard proto | Everything: animations (cell-eased), curly underlines |
| `standard` | truecolor ANSI, no sync guarantee | Full layout/design, animations off, internal double-buffer against flicker |
| `basic` | no capability replies | Correct and complete, no probed refinements; border charset follows `unicode_boxes` (§7.1), not this tier |

**Capability register (amended 2026-08-21, C1).** Every capability view
consumes is decided by a probe that carries the fact being asked about.
An environment variable may be a hint that shortens a probe, never the
sole oracle: `ssh` forwards neither `COLORTERM` (it is in neither sshd's
default `AcceptEnv` nor ssh's `SendEnv`) nor most of what a terminal
knows about itself, so a capability bound to one is a capability that
silently degrades on every remote session. A capability with no row here
does not exist: adding one to `TermCaps` without its row is a build
failure, not a review note.

| Capability | Authoritative probe | Hint (never sole oracle) | Absent/unanswered ⇒ | Gates |
|---|---|---|---|---|
| `sync` | DECRQM mode 2026 (`ESC [ ? 2026 $ p`); the DECRPM reply `CSI ? 2026 ; Pm $ y` with `Pm` `1` or `2` | — | `false` | BSU/ESU bracketing |
| `truecolor` | DECRQSS SGR readback: set a known 24-bit color, read `ESC P $ q m ESC \` back, reply preserves the RGB triple | `COLORTERM=truecolor\|24bit` (decides when the probe is silent; corroborates otherwise) | the `COLORTERM` hint decides | tier, color derivation |
| `kitty_kbd` | Kitty keyboard progressive-enhancement query (`ESC [ ? u`) | — | `false` | key encoding |
| `unicode_boxes` | Cursor-position readback (CPR) after writing one box-drawing glyph: advanced exactly one column ⇒ the terminal treats the sequence as one cell (a terminal that is not decoding UTF-8 advances further) | `LANG`/`LC_ALL` naming UTF-8 (decides when the probe is silent; corroborates otherwise) | the locale hint decides | border charset (§7.1) |
| `kitty_graphics` | Kitty graphics query action (`ESC _ G i=31,s=1,v=1,a=q,t=d,f=24;AAAA ESC \`); reply `ESC _ G i=31;OK ESC \` | — | `false` | image pixels (half-block cells when `false`); mpv `--vo=kitty` vs `--vo=tct` |
| `picture_files` | Kitty graphics query by temporary file (`ESC _ G i=32,s=1,v=1,a=q,t=t,f=24;<base64 path> ESC \`); reply `ESC _ G i=32;OK ESC \` | — | `false` | a live frame sent as a file path (capped inline base64 when `false`) |

A probe answers the question it can actually ask. The `unicode_boxes`
readback proves the terminal's cell accounting, not the font's coverage:
a terminal whose font lacks `╭` still advances one column and renders
tofu. That is the best evidence obtainable from the wire, it is strictly
better than an environment variable, and the honest reading is "this
terminal treats a box glyph as one cell" — not "this glyph is legible".

All five ride the one batched startup probe, fenced by DA1 (`ESC [ c`) —
one write, replies read until the fence answers or the probe deadline
expires, never repeated and never on the key-dispatch path. The probe's
cost is inside the §3.1 `shell_visible_ms` budget, which is where a
regression in it must show up.

**Tier is derived from the register, and gates nothing on its own** —
amended 2026-08-21 (C1), superseding "a tier governs what is *probed and
assumed* … border charset, animation". Tier is coarse UX vocabulary for
the experience table above; behavior gates on the individual capability
(`sync` for BSU/ESU, `unicode_boxes` for the border charset (§7.1),
`kitty_kbd` for key encoding, `truecolor` for color derivation,
`kitty_graphics` for image pixels and the player's video output). A
capability that a tier merely correlates with is not a probe for it. The
one thing a tier decides by itself is presentation: animation runs on the
`full` tier only (§7.1 motion).

Nor does a tier gate color: every tier emits 24-bit SGR, because the grid
nvim hands over is 24-bit and a palette approximation applied to chrome
alone would leave the two halves of the screen disagreeing. Terminals that
cannot render truecolor degrade the SGR themselves, uniformly, which is the
only place the approximation can be consistent.

**The capability line is a diagnostic, not startup output.** The resolved
register is written to `VIEW_LOG` with the other startup diagnostics on
every launch. It is printed to the terminal only when the user asked for
it — `--print-caps`, or a `--tier` override, which is a claim about the
terminal that deserves an acknowledgement. A line printed unconditionally
in raw mode before the alternate screen is entered is invisible at
startup and reappears as debug spew on quit, which is worse than no
diagnostic at all.

Degradation is a first-class tested surface (golden snapshots per tier, §13),
not a fallback apology.

### 7.1 Design language (drafted 2026-08-04; pending user ratification)

The tier table above names "cell-eased animations" without defining it; this
section is the concrete visual system P4 builds to, so candidate surfaces are
judged against renderings rather than adjectives. Reference renderings (Dracula, `full` tier) live in
`assets/mockups/`; Dracula is the reference *rendering*, not the theme —
every token below derives from the user's live colorscheme via the §7
bridge, and the derivations a user names are the `[ui.tokens]` keys in §11. Golden
snapshots per tier (§13) become the enforcement once the surfaces exist.

**Elevation.** Three background steps, derived, never hardcoded:

| Token | Derivation | Used by |
|---|---|---|
| `surface.base` | `Normal` bg | the grid |
| `surface.raised` | `NormalFloat` bg when the scheme defines a distinct one, else base with 8% of fg mixed in | every float: palette, picker, prompts, toasts, AI panel |
| `surface.dim` | base with 30% black mixed in | shadows, modal backdrop |

**Shadow.** Every float composites a drop shadow: the backdrop cells in the
float's footprint offset by (+1 row, +2 cols) — clipped exactly to that
offset footprint — keep their glyphs but restyle to `surface.dim` bg with
fg blended 70% toward it. A shadow is a restyling of what lies beneath, not
a black block, and because it is computed inside the view-side z-ordered
compositor it structurally cannot bleed past its region the way `winblend`
pseudo-transparency does. No other transparency exists in the system.

**Modal backdrop.** While a native surface holds `Focus::Native` (palette,
picker, confirm prompt), the grid beneath paints with fg blended 40% toward
bg. Focus becomes legible at a glance instead of inferred from a cursor.
Applies on every tier, since color is not tier-gated.

**Borders and spacing.** Rounded corners `╭ ╮ ╰ ╯` whenever the terminal
draws box-drawing glyphs, on every tier — corner glyphs are font coverage,
not a color, synchronization, or keyboard-protocol capability, so the
register's `unicode_boxes` row (§7) is the only input to this choice. A
terminal that does not draw them falls back to ASCII `+ - |`, which is the
honest degradation: square Unicode corners (`┌ ┐ └ ┘`) are not a fallback
for rounded ones, since any terminal that draws `┌` draws `╭`, and view
ships no third border set (amended 2026-08-21, C1). Border fg is `accent`
blended 50% toward the surface's bg (`FloatBorder` when the scheme defines
it). A float's title
renders inside the top border run, space-padded, in **`FloatTitle` fg,
bold** — amended from `accent` fg at the P4 exit drain (2026-08-09,
coordinator ruling, reported to the user): the `accent` vocabulary below is
unimplemented tree-wide, `hl-FloatTitle` is nvim's own builtin for exactly
this element, and a switching user's colorscheme already drives it, so
parity with the editor being migrated from beat a role no code resolves.
The fg comes from that group over the surface's own bg, so the top edge
still reads as one continuous run; bold applies on every tier, since on a
terminal with no color an attribute is the only way a title can outrank the
border it sits in. Panels keep
at least one row / two cols of padding inside the border; content never
touches a border cell. Selection bars span the full inner width on
`surface.sel` with a `▌` accent marker in the left padding column.

**Accent roles.** Semantic, derived from highlight groups; components name
roles, never colors:

| Role | Derived from | Dracula renders as |
|---|---|---|
| `accent` | `Function` fg (fallback `Statement`) | purple |
| `match` | `IncSearch`/`Search` fg | pink |
| `info` | `DiagnosticInfo` | cyan |
| `success` | `DiagnosticOk`, git add signs | green |
| `warn` | `DiagnosticWarn` | yellow |
| `error` | `DiagnosticError` | red |
| `surface.sel` | `PmenuSel`/`Visual` bg | `#44475a` |

**Motion** (`full` tier only; `standard` and `basic` paint final frames
directly). Rules first, catalogue second:

1. **State-first.** The model reaches its final state on the first frame;
   motion is presentation-only interpolation toward what is already true.
   Nothing waits on an animation and no animation adds latency to the
   input path.
2. **Interruptible.** Any input during an animation completes it on that
   frame.
3. **Ordinary paints.** Animation frames go through the same paint path
   inside the §3.1 budgets, ticked by the runtime's existing timer effect
   — no dedicated thread, and the paint loop still never awaits RPC.
4. **Two durations.** `motion.fast = 80 ms`, `motion.slow = 120 ms`;
   ease-out for enters, ease-in for exits, quantized to cell steps for
   position and theme steps for fades. Anything longer than 120 ms is
   latency wearing a costume.
5. **Position-aware, and pausable.** A stacked surface's dismissal timer
   belongs to the *slot*, not to the notice: only the top slot's timer
   runs, and a notice's timer starts when it arrives there, never when it
   was created. The pause key stops every slot timer at once and the
   stack holds for as long as pause is on; turning it off arms the top
   slot for a full timeout rather than the remainder, because a notice
   that was paused mid-read has not been read yet — pause is the same
   timer, not a second mechanism. Below the `full` tier there is no
   interpolation (rule 1's state-first frame is the only frame), and the
   slot timers and the pause key behave identically: motion is
   presentation, timing is behavior.

| Surface event | Motion |
|---|---|
| Palette / picker open | bg and border fade up through 3 theme steps at final geometry, `fast` ease-out; no position animation on open |
| Palette / picker close | instant — dismissal returns focus and must feel like release, not choreography |
| Toast enter | slides 3 cells in from the right edge, `fast` ease-out; enters at the bottom of the stack |
| Toast exit | the top slot's toast slides out to the right edge, `slow` ease-in, and the toasts beneath it slide up one slot over the same interval — one motion, not two (amended 2026-08-21, C4) |
| Tree expand | children reveal top-down over `fast` |
| Tree collapse | instant |
| List scroll / selection move | instant, always — smoothness in a list is latency, not interpolation |

Config surface (every key optional; defaults derive as above):

```toml
[ui]
motion = "on"        # "off" for reduced motion; ignored below full tier
backdrop = "dim"     # "none" keeps the grid at full brightness under modals

[ui.tokens]          # explicit values override theme derivation per token
accent = "auto"
```

---

## 8. Startup sequence

1. Paint UI shell (statusline frame, empty grid, spinner) — target ≤ 50 ms,
   themed from the §7 cache.
2. Immediately spawn engine and attach (attach precedes config sourcing,
   §5.1); the user's config sources with the UI live.
3. Keys typed before the engine is ready are buffered and replayed in order
   after attach (bounded; overflow drops with a toast, never silently).
4. Post-`VimEnter` (blocking rpcrequest): register native mappings (§5.3),
   apply reconciliation (§5.5), re-derive theme.
5. Stream first grid content as it arrives; swap spinner for buffer.
6. `doctor`-grade checks (version pin, tier, PATH-nvim drift) report as
   toasts, never block.

---

## 9. Native features (v0.1)

Each is a `view-native` sub-component with its own Model/Msg/update, rendered
as a Surface overlay, acting only via `Effect::Rpc`. Each ships with: config
toggle (disabling returns that surface to the user's plugins), theme
compliance, budget from §3.1, oracle non-interference test (feature open ≠
engine state drift).

| Feature | Replaces for the 90% case | v0.1 scope |
|---|---|---|
| Fuzzy picker | telescope | files / buffers / live-grep; `nucleo` matcher; streaming results; preview pane via RPC buffer read |
| File tree | neo-tree / netrw | toggleable sidebar, git status decorations, file ops via RPC/fs effects |
| Statusline | lualine | mode (`msg_showmode`, incl. macro `recording @q`), pending `showcmd`, file, diagnostics (RPC), git branch, ruler/position; single-line |
| Notifications | nvim-notify / noice messages | `ext_messages` with kind-aware routing (table below), `vim.notify` re-pointed at the engine default (§5.5) so a plugin's own float never composites over view's chrome; a slot-timed toast stack, a pause key, and a scrollable history with per-entry copy and dismissal (§7.1 motion, table below); kills "Press ENTER" without ever eating a prompt |
| Command palette | noice cmdline | `ext_cmdline` → centered floating palette with completion rendering (`ext_popupmenu` when sourced from cmdline) |
| Key profiles (amended 2026-09-23, tiled UI) | a tiling desktop's window keys (omarchy's chords) | `[keys] profile = "auto" \| "desktop" \| "editor"`. `desktop` registers the 47 omarchy chords as view's window, surface and tabpage keys, on `Super` where the terminal speaks the kitty keyboard protocol and `Alt` everywhere else (`[keys] desktop_modifier`); `editor` leaves those chords to the desktop and keeps nvim's leader keys. `auto` derives `desktop` on an ssh session or a bare tty and `editor` on a GUI desktop, macOS or Windows. Each chord is a `[keys.desktop]` row; an empty value unbinds it. Chords are registered behind the takeover's claims, and input typed during launch is held until they are, up to a bound (`docs/keymaps.md`, Key profiles) |

Invented capabilities — also v0.1 core (ruled 2026-08-05; plans authored at
the P4 exit, supervision and remote editing sequenced first). These are not
plugin replacements: each is possible only because the UI and the engine are
separate processes with view interposed on every keystroke and frame.

| Capability | v0.1 scope |
|---|---|
| Engine supervision | The UI survives an engine hang or crash: stall detection, interrupt offer, automatic restart with swap (`-r`) rehydration — a misbehaving plugin cannot take the editor down |
| Detach and reconnect | Leave a session running and come back to it, on this host or a remote one, with unsaved text intact (§5.6) |
| Remote editing | Engine spawned over SSH, paint and input local, speculative echo hides link latency (§5.6); clipboard already identical local/remote via OSC52 (§5.3) |
| Session DVR | Opt-in (`[dvr] enabled`). Scrub back through the painted frames held in a bounded ring, branch a fresh engine from any frame by replaying the recorded input, export the frames and input as a versioned clip file and play it back in view |
| Key introspector | `:View keys`: which mapping fired, whose it was, what it displaced — live, over the key-claim reporting layer (§5.3) |
| Image viewing | Opening an image from the command line, the tree or the picker shows it in the image surface (overlay by default, a window by config); nvim never loads the image bytes, and a windowed image is a native scratch window the engine lays out like the tree's. Pixels use kitty Unicode placeholders when `kitty_graphics` is true and half-block cells otherwise; the same pixels show in the picker preview and on tree hover. Engine-side opens (`:e pic.png`, any plugin that ends in `:edit`) reach the same dispatch. |
| Media playback (ruled 2026-08-07; open-dispatch ruled 2026-08-08) | `view file.mp4` / audio: full-terminal handoff to `mpv`. The four entry points (a command-line argument, a tree select, a picker accept, and an engine-side open such as `:e clip.mp4` or any plugin that ends in `:edit`) run one shared open-dispatch, the same type detection that routes a path to a buffer, the image surface or the media handoff, so selecting a video in the tree plays it. `[media] player` is resolved on PATH and never bundled, with doctor guidance when it is absent; mpv runs with `--vo=kitty` when `kitty_graphics` is true and `--vo=tct` otherwise, and its audio is mpv's own. view loans mpv the terminal and reclaims it when mpv exits. Plan 2026-10-03-s5-media-image.md owns the mechanism; composited in-pane playback arrives with the workspace arc (§15.1) |
| Agent-fleet attention | Up to eight agents in one editor, listed by who needs a decision first; picking one opens the review, file or line it asks about, and an agent is ended from the list to free its slot. `[ai] fleet = false` removes the agent list and its keys; no plugin is replaced, so nothing is handed back. |

`ext_messages` routing — owning messages means owning *dialogs* (it forces
`cmdheight=0`; the engine's message area ceases to exist):

| Message kind | Treatment |
|---|---|
| `confirm`, `return_prompt`, inputlist-class | Modal native prompt overlay: takes `Focus::Native`, replies via RPC. The engine is *blocked* on these — a timeout toast here would hang first-run plugin bootstraps. Also captured in history, matching the `emsg`/transient rows below — amended at the P4 exit drain (2026-08-09, coordinator ruling, reported to the user): a `:messages`-style scrollback that dropped the confirm prompt the user just answered would be the surprising behavior, not the documented one, and nvim `:messages` parity is the migration contract this row exists to honor |
| `emsg` / `echoerr` | Sticky toast until dismissed; captured in history |
| `msg_showmode` / `msg_showcmd` / `msg_ruler` / `search_count` | Statusline segments (macro recording must always be visible) |
| everything else | Transient toast, stacked; its dismissal timer runs **only while it occupies the top slot** — a notice that arrived behind others has not been read yet, and a timer that starts on arrival retires it before it was ever visible. Captured in scrollback history (amended 2026-08-21, C4). One exception, at startup only: while a surface conflict is being resolved, a transient goes to the history instead of the stack, per §5.5's first-launch contract — it is captured either way, and the exception ends at the first keystroke |

**View's own notices choose their lifetime (amended 2026-08-21, C2).** A
notice view raises about itself is transient like any other message
unless it asserts a condition the user must act on — a surface conflict
and its remedy line, which is worthless if it expires before it can be
read. Those stand for as long as the condition does, and are retired from
the history overlay, which lists what is standing and takes an entry down
on request. Being persistent they take no stack slot, so a standing
notice never freezes the transients behind it.

**Reading a notice is a first-class operation (amended 2026-08-21, C4).**
A notice can vanish mid-read, and the most common thing a user wants out
of one is a path they cannot select in time. So: a pause key toggles
expiry off for the whole stack, and it stays off while pause is on; a
notice that stands until its condition ends is taken down from the same
overlay that lists it; the history overlay is
scrollable rather than a single screenful; and a per-entry copy key
routes through the same clipboard path a `"+y` takes (system clipboard
plus OSC 52, so a remote session copies to the local machine), reporting
when no system clipboard is reachable rather than silently copying
nowhere.

Candidates for the first release (recorded, not dropped — pitch before any is cut; ruled 2026-09-04: there is no later milestone):
which-key-style hint overlay, minimap, inline git hunks, popupmenu
documentation panel, session/project switcher.

---

## 10. AI integration (native, first-class)

Differentiator: an **agent-native terminal editor**. Today, agentic coding in
nvim means Lua-plugin UIs (avante, codecompanion) with the exact jank view
exists to kill. view treats the agent as a peer subsystem with native UI.

### 10.1 Architecture

- `view-ai` implements a client for the **Agent Client Protocol (ACP)** —
  JSON-RPC over stdio to agent processes (Claude Code, Gemini CLI, any
  ACP-speaking agent). One protocol, any agent; view proxies no credentials —
  agents own their own auth. *(Verify current ACP spec/version via context7 at
  implementation time; protocol is young.)*
- Agent sessions are tokio tasks emitting `Msg::Ai`; the panel is a native
  overlay (streaming markdown, tool-call status), toggled via a real nvim
  mapping like every native feature.
- **Context flows out** via RPC reads: current buffer, selection, cursor,
  diagnostics, quickfix — assembled by `view-ai`, never by scraping the
  screen.
- **Edits flow in** as reviewable native diff overlays: hunk-by-hunk
  accept/reject rendered by view, applied through batched
  `Effect::Rpc(nvim_buf_set_text …)` calls, **one undo entry per review,
  not per accept**: the first accept of a review opens the entry and every
  later accept joins it, so a single `u` retracts the whole review. Never
  one entry per line-range within a hunk, and never an accept chain joined
  onto the user's own preceding edit. **Amended 2026-08-21.** This line
  promised "one undo step per accept (undojoin policy)" until the plan's
  `ea41a92` found that promise unsatisfiable: `:undojoin` merges into the
  previous entry by construction, so per-hunk undo stepping is not
  representable with it at all, and the two halves of the old wording
  contradicted each other. The spec follows the mechanism rather than
  asking the mechanism to follow it. Hunks rebase live against concurrent user edits
  (`nvim_buf_attach` change events adjust offsets); a hunk whose context no
  longer matches is marked stale and re-diffed — never force-applied. Edits
  to files with no loaded buffer are reviewed in an RPC-loaded hidden buffer
  and written through the engine.
- **Out-of-band writes are detected, not pretended away.** view routes what
  ACP lets it route (client fs capabilities), but agents with shell tools
  can write disk directly — no client can prevent that. view watches the
  workspace; on external change to a loaded buffer it drives the engine's
  checktime path, with a conflict UI when unsaved edits collide. The §2 rule
  holds unconditionally for view's own subsystems; for agents it is
  routed-where-possible + detected-always, and the docs say so plainly.

### 10.2 Scope line (v0.1)

In: ACP client, agent panel, context providers, native diff review, workspace
fs-watch + conflict UI, config (`[ai] agent = "claude-code"` or arbitrary
command), per-project trust prompt before first agent launch, and up to
eight agent sessions inside one view with an attention list ordered by which
agent needs a decision first, where selecting an agent lands on the review,
file or line it is asking about (amended 2026-10-03, C2 agent-fleet
attention, folded into the initial release by the 2026-09-04 ruling). Out
(recorded candidates): inline ghost-text completions (users' existing plugins
keep working meanwhile), orchestration across processes (a socket API, a
daemon, or agents hosted in a multiplexer's panes; herdr and tmux stay the
tools for hosting processes), embedded model serving.

Existing AI nvim plugins remain fully functional throughout — compat contract.

---

## 11. Config

view-level config only; every key optional with a derived default (nothing
required that view can determine itself). Empty or absent file = full
experience.

```toml
# ~/.config/view/view.toml (XDG paths; all keys optional)
[ui]
tier = "auto"              # auto | full | standard | basic
theme = "auto"             # auto = derive from nvim colorscheme
panes = "auto"             # auto | tiles | nvim -- tiles: a frame per
                           # window with its status in the bottom edge and
                           # the top row; nvim: nvim's separators and view's
                           # bar. auto = nvim under a tiling window manager,
                           # else tiles (amended 2026-09-23, tiled UI)
gaps = true                # false: neighbouring frames share their edges
fit_active = false         # true: every window you move into is fitted to
                           # its longest visible line
pill_caps = "auto"         # auto | round | flat -- how each top-row pill
                           # ends; auto = round where box glyphs are one
                           # cell wide
tile_titles = {}           # filetype -> title for a tile a plugin fills

# theme switchers edit `[ui] theme` and the `[ui.tokens]` paths; they are
# fixed, and live in this one file
[ui.tokens]
accent = "auto"            # the active tile's frame colour; auto = derive
                           # from the colorscheme, or a hex colour

# placement, anchor and size for each of view's own surfaces; overlay is a
# float, windowed a window of its own in nvim's layout
[ui.surfaces.tree]
placement = "overlay"      # overlay | windowed
anchor = "left"            # left | right
size = 30                  # share of the terminal width, 15..70;
                           # [native] tree_width is this key's older name

[ui.surfaces.agent]
placement = "overlay"      # overlay | windowed
anchor = "right"           # left | right
size = 30                  # [ai] panel_width is this key's older name

[ui.surfaces.palette]
placement = "overlay"      # overlay | windowed
anchor = "center"          # overlay: center | top | bottom;
                           # windowed: top | bottom (default bottom)
size = 40                  # share of the terminal height

[ui.surfaces.notifications]
placement = "overlay"      # overlay | windowed -- toasts, or the message
                           # stream (a ticker at top/bottom) in a window
anchor = "top-right"       # overlay: the toast stack's corner;
                           # windowed: left | right | top | bottom
size = 30                  # share of the width (left/right) or height

[ui.surfaces.image]
placement = "overlay"      # overlay | windowed
anchor = "center"          # overlay: center; windowed: left | right
size = 70                  # share of the terminal; 50 when windowed

[ui.surfaces.media]
placement = "overlay"      # overlay | windowed -- the media tile
anchor = "center"          # overlay: center; windowed: left | right
size = 70                  # share of the terminal; 50 when windowed

[media]
mode = "auto"              # auto | pane | handoff -- pane plays in the
                           # media tile, handoff lends the terminal to
                           # the player, auto takes the tile where the
                           # player library is found

[ui.surfaces.browser]
placement = "overlay"      # overlay | windowed -- the browser tile
anchor = "center"          # overlay: center; windowed: left | right
size = 70                  # share of the terminal; 50 when windowed

[browser]
enabled = true             # false: :View browser answers with a notice
binary = "chromium"        # optional; otherwise the first Chromium-family
                           # browser on PATH or in the macOS application
                           # folders
profile = "ephemeral"      # ephemeral | persistent -- persistent keeps
                           # logins in view's state directory
home = "about:blank"       # http, https or about:blank; a bare host
                           # opens over https

[engine]
nvim_bin = "bundled"       # "bundled" | absolute path
detachable = false         # true: every launch is a session that survives detach
appname = ""               # NVIM_APPNAME passthrough for isolated profiles
single_grid = false

[native]
picker = true
tree = true
statusline = true
notifications = true       # false also detaches ext_messages (§5.5)
palette = true             # false also detaches ext_cmdline/ext_popupmenu (§5.5)
# tabline                  # no fixed default: on under panes = "tiles", off
                           # under "nvim"; a written value wins. On, view
                           # draws the top row; off detaches ext_tabline
tabline_shows = "tabs"     # tabs | buffers -- what the top row names while
                           # one tabpage is open
tree_width = 30            # tree sidebar's share of the terminal width, 15..70

[keys]
sidebar_wider = ["<S-Right>", "<C-w>>"]     # resize the focused sidebar; one
sidebar_narrower = ["<S-Left>", "<C-w><"]   # notation or a list, chords of two
composer_newline = ["<S-CR>", "<M-CR>"]     # break a line in the AI composer
toggle_gaps = "<leader>ug"                  # gaps on and off, live
cycle_surfaces = "<leader>uw"               # step the tree, agent panel,
                                            # palette and notifications
                                            # together: config -> windowed
                                            # -> overlay -> config
profile = "auto"           # auto | desktop | editor (§9, Key profiles)
desktop_modifier = "auto"  # auto | super | alt -- auto = super where the
                           # terminal speaks the kitty keyboard protocol

[keys.desktop]             # one row per chord, 47 rows, each at its default
# focus_left = "<D-Left>"  # a written row is taken as written; "" unbinds

[supervision]
auto_restart = true        # false: surface a dead engine and wait for a manual restart

[dvr]
enabled = false            # true: record painted frames and input for rewind
max_mb = 64                # memory the recording holds; oldest frames drop past it

[ai]
enabled = true
agent = "claude-code"      # ACP agent id or ["cmd", "args…"]
panel_width = 30           # agent panel's share of the terminal width, 15..70
fleet = true               # false: one agent per view, no agent list

[ai.review]
open_target = "current"    # current | split -- where a proposal's file opens
                           # when no window already has it
```

CLI flags mirror config (`--tier`, `--nvim-bin`); precedence: flags > env
(`VIEW_*`) > file > derived defaults.

---

## 12. Error handling & resilience

- Terminal guard: raw mode / alt screen restored on every exit path including
  panic (Drop guard + panic hook). A crashed view never leaves a broken
  terminal.
- Engine failures: §5.1 supervision. User text is never lost by a view fault:
  view holds no authoritative text (§2), and engine restarts inherit nvim's
  swapfile/session safety.
- All lib-crate errors are typed; the bin maps them to actionable messages
  (and `doctor` explains environment-shaped failures: missing bundled engine,
  tier misdetection, ACP agent not found).
- Triage flow (day-2 trust): `view --clean` (§5.6) answers "view or config"
  in one command; `doctor` prints the exact bare-nvim repro invocation
  (`nvim -u <resolved-init>`) so any breakage bisects to view / engine /
  config in two steps.
- AI failures degrade to a panel-local error state; they can never stall the
  paint loop or the engine stream.

## 13. Testing & the oracle

The moat. CI-gated from P3 onward; nothing merges that fails it.

1. **Core tests:** pure `update()` → table-driven + property tests, no
   harness. Every Msg/Effect pair reachable headlessly.
2. **Differential oracle (`view-oracle`):** scripted input sequences run
   through (a) view headless with a vt100-parser terminal double and (b) a
   reference nvim with a UI attached over RPC using the *identical
   ext-option set* (a bare `--headless` nvim renders no grid to compare).
   The equivalence relation is explicit:
   - **State parity (exact):** buffer text, cursor, mode, registers, marks —
     RPC probes on both sides.
   - **Grid parity (masked):** engine-grid regions only; view-owned chrome
     (statusline, toasts, overlays) masked out; ext-layer structural
     differences equalized by the matched attach options.
   - **Quiesce protocol:** diffs are taken only when both sides are idle —
     N ms of redraw-event quiescence under a controlled clock, timers
     drained or disabled, fixed seeds, hermetic env (pinned HOME, TERM, grid
     size). Divergence outside the relation is a bug; a flaky-by-timing diff
     is a harness bug, equally filed.
   Gates every strangled subsystem (§15): parity proven over that
   subsystem's committed corpus manifest before a Rust path replaces a
   delegated path.
3. **Compat suite:** real-config matrix — bootstrap lazy.nvim + top plugins
   inside view's engine; drive interactive flows; assert zero errors and
   expected UI. The matrix must include the UI-owning class (§5.5) — lualine,
   noice, nvim-notify, nvim-tree/neo-tree, dressing, fidget — each asserted
   in all four §5.5 states, alongside the semantic class (telescope,
   nvim-treesitter, nvim-cmp, mini.nvim, which-key). **The unaccommodated
   state is first-class and load-bearing (amended 2026-08-21, C3):** it runs
   the plugin's own default or documented configuration with zero fixture
   adjustment, **under view's own default `[native]` settings**, and asserts
   what the user actually sees on a first launch — including, where the
   plugin claims a surface view attached, view's single conflict notice and
   the absence of the plugin's own complaints from the toast stack.
   The adjusted configuration remains as a second state, representing view's
   *recommended* setup — it is evidence about a config already adapted to
   view, which is the inverse of the migration contract, and it may never be
   the only state. **A fixture accommodation with no paired unaccommodated
   state is a suppressed migration defect.** The suite enforces this rather
   than trusting review: a scenario state declares whether it wants
   accommodations, every accommodation in a fixture must sit behind that
   declaration, and a ui-owning scenario that declares no unaccommodated
   state fails to load. A semantic-class scenario must additionally exercise
   the surfaces view externalizes wherever the plugin touches them (a
   completion plugin asserted only in insert mode leaves the cmdline path —
   the one that breaks — untested). A fresh-machine
   scenario (cold lazy.nvim bootstrap including its interactive prompts) is
   mandatory. The maintainer's own daily config is a standing scenario
   (§5.4). The published compat-evidence page (anodizer docsite pattern) has
   a defined row schema — plugin, version, engine pin, scenario, state
   (one of present / unaccommodated / superseded / deferred / native-only),
   result, date — a coverage model (top-N by plugin-manager download rank
   per compat class), and a staleness rule: every engine-pin bump re-runs
   the matrix and re-dates the page.
4. **Perf harness (`view-bench`):** criterion micro-benches (hot paths) + pty
   end-to-end latency measurements implementing §3.1 under the §3.4
   measurement spec; baseline file in-repo per machine class; gating is the
   §3.1 paired-ratio rule. Scenarios run paired against bare nvim on the
   same resolved config (§5.4), minimal and heavy-config fixtures both, plus
   a `:terminal` output-flood scenario (the known slow path for external
   UIs). Windows measurements run over ConPTY and gate the §14 tier
   promotion.
5. **Tier goldens:** ANSI snapshot tests per tier via vt100 emulation.
6. **Fuzz:** random keystroke storms view-vs-oracle; divergence minimized and
   filed as a bug, never waived.
7. Windows/macOS validation over `ssh winserver` / `ssh mbp` (real evidence,
   not CI-only), per standing practice.

## 14. Platform targets

Linux and macOS tier-1 from P1; Windows tier-2 (crossterm + bundled nvim zip)
promoted to tier-1 before v0.1 ships. Promotion is a named P6 exit criterion:
§3.1 budgets measured over ConPTY (§13.4) and validated on winserver — not
deferred to CI faith. Detachable sessions are Unix-only until that work.

## 15. Strangler roadmap (a direction, never a milestone)

Order by user-felt-latency × oracle tractability; each step lands only behind
its differential suite. Recorded intent, not v0.1 scope:

1. Fuzzy/search paths already native (picker) — extend to `:grep`-class flows.
2. Syntax/render pipeline (view-side treesitter highlighting for the visible
   viewport; note: query dialects differ from nvim-treesitter's — translation
   required, oracle-verified).
3. LSP UI surfaces (diagnostics rendering, hover, signature help) over
   engine-owned LSP state.
4. Core buffer/editing: last — slated for a dedicated feasibility and
   effort/maintenance-vs-benefit assessment after the first release (user ruling
   2026-08-08: fresh-eyes evaluation, not foreclosed in advance); moves only
   if the oracle can prove parity per permutation and the perf win is
   measured, not assumed.

Each subsystem's gate includes a **corpus manifest committed before
implementation starts**: the exact input set parity is claimed over (file
set, grammar/LSP versions, locales, encodings, terminal sizes). "Parity
proven" means proven over that manifest — no manifest, no strangling.

### 15.1 Terminal workspace arc (ruled 2026-08-07; in the first release per the 2026-09-04 ruling)

The identity extension past v0.1: "use it for anything you can view" —
files, another machine's tree, pictures, websites, videos — bridging a bare
server and a minimal desktop experience from one terminal binary. Larger
lifts explicitly deferred out of v0.1 by the user (2026-08-07); the v0.1
graphics substrate (§9 image viewing) and media handoff are their seeds.

- **Pane compositor**: generalize the single-grid-plus-overlays surface to N
  tiled content surfaces (engine grid, browser, media, image, remote tree)
  with a tiling layout tree; the overlay class persists alongside, per
  element non-negotiable (notifications), default, or configurable.
- **Browser pane**: CDP-driven **system** Chromium (`chromiumoxide`) —
  screencast frames painted through the §9 graphics substrate, input
  forwarded via the CDP Input domain, qutebrowser-style modal bindings with
  injected-JS link hints owned by view (theme- and keymap-coherent). The
  browser is detected, never bundled; `doctor` guides when absent.
- **In-pane media**: mpv composited into a pane (IPC or libmpv), replacing
  the v0.1 full-terminal handoff shape.
- **Servo watch**: the long-term in-process replacement for the CDP path
  once its embedding API stabilizes and open-web compat suffices;
  controlled-content surfaces (docs/HTML preview) may adopt it earlier.

## 16. Release & distribution

- Released by **anodizer** as a tested pair: view binary + pinned nvim per
  platform, checksummed, cosign-signed. A view release is never validated
  against a floating engine version.
- `--nvim-bin`/config override honored; `doctor` warns on drift from the pin.
- The engine runs with its own `$VIMRUNTIME` exported and the bundled binary
  fronted for child processes, so plugins that shell out to `nvim` or read
  the runtime see the pin — not whatever is on PATH; `doctor` reports
  PATH-nvim vs pin drift.
- ACP agents needing adapters (e.g. Claude Code via its ACP adapter) get
  them auto-provisioned on first `[ai]` use, pinned and checksummed like the
  engine — "no post-install steps" spans the AI feature too.
- Single install command; no post-install steps. Repo: `/opt/repos/view`,
  master branch, tj-smith47 identity, machine-local `.claude/` session files gitignored (spec/plans/hooks tracked), Taskfile from
  day one.

## 17. Phases (implementation plans derive from these)

```
P0  Repo bootstrap: workspace, Taskfile, CI, lint/audit hooks, .claude rules
P1  Engine seam: spawn/attach, own RPC client, raw grid painted via ratatui,
    latency measurement v0 (measure from the first week)         ← editable
P2  Elm core + Surface + input/focus + tiers + ext_cmdline/messages/tabline
P3  Oracle + compat suite + bench harness + CI gates              ← the moat
P4  Native features: picker, tree, statusline, toasts, palette + theming
P5  AI: ACP client, agent panel, context providers, diff review
P5.5 Invented capabilities (§9, ruled v0.1 core): supervision, remote
    editing, session DVR, key introspector, image viewing, media handoff —
    plans authored at the P4 exit, supervision + remote sequenced first
P6  Polish: multigrid attach + panes, config surface, doctor, docs, tier
    goldens, Windows tier-1 promotion (ConPTY-gated, winserver-validated)
                                                                  ← v0.1
P7  Workspace arc (§15.1): pane compositor, browser pane via CDP,
    in-pane media
```

Every phase ends with: `/verify` clean, its §3.1 budgets measured, its oracle/
bench additions in CI, and a dogfooding note. P3 sits deliberately before
features: the compounding assets (oracle, evidence) front-load ahead of the
copyable ones (polish).

## 18. Decision log

| Decision | Chosen | Runner-up, and why not |
|---|---|---|
| Engine contract | C1: embed real nvim at RPC seam, strangle behind oracle | In-tree C fork (neomacs play): upstream merge treadmill; kept as escape hatch. Clean-room: unattempted by anyone, breaks always-working rule |
| Primary frontend | TUI (ratatui/crossterm) | GUI-first: terminal is the primary use case |
| App architecture | Elm-shaped core, hand-rolled thin runtime | bubbletea-style framework dependency: the runtime IS the editor's control loop; frameworks own what we must own. Extracting ours later stays open |
| RPC client | Own thin client (rmpv + blocking threads) | nvim-rs: LGPL-3.0 static-link friction + unstable API |
| Runtime model (amended at P1 exit) | Sync event loop + std threads at the engine seam; async confined to view-ai from P5, bridged at the crate boundary | tokio throughout (original §5.2 text): re-opens a twice-hardened concurrency seam three phases before async has a consumer; scheduler layers on the latency-critical path; the sync unified loop is itself the latency fix. Two-way door: bridging the seam into a runtime later is exactly what the wrapper would have done |
| Fuzzy matcher | nucleo | skim/fzf bindings: slower, external-process shape |
| Buffer truth | Engine-only, RPC-mediated (hard rule) | Mirrored buffer state: vscode-neovim's permanent desync bug class |
| AI protocol | ACP (agent-agnostic) | Bespoke per-agent integrations: N× maintenance, no ecosystem leverage |
| Engine distribution | Bundled pinned pair + override | System nvim default: compat claims float against unknown versions |
| Native-vs-plugin overlap default | Native wins, per-feature opt-out, runtime supersession only (§5.5) | Defer-to-plugins default (reviewer-recommended): maximally unsurprising, but ships the product hidden — the migration audience would never see what view is |
| First-release scope (ruled 2026-08-05) | Five invented capabilities (§9: supervision, remote editing, session DVR, key introspector, image viewing) ship in v0.1 as core features alongside AI | Post-v0.1 rollout: differentiation would rest on refined plugin equivalents alone, which reads as repackaged nvim rather than a new category |
| v0.1 media playback shape (ruled 2026-08-07) | Full-terminal handoff to detected system mpv; doctor-guided | Composited in-pane playback: requires the workspace-arc pane compositor and lands with it |
| Float title style (§7.1, ruled 2026-08-09 at the P4 exit drain) | `ChromeGroup::FloatTitle` (nvim's builtin `hl-FloatTitle`) fg over the surface's own bg, bold on every tier | §7.1's original `accent` fg: the accent role vocabulary is unimplemented tree-wide (no code resolves `Function`/`Statement` into a role), so it would have shipped as a hardcoded style nvim has no way to reach — the opposite of the migration audience's expectation that their colorscheme drives view's chrome. Coordinator ruling, reported to the user; §7.1 is itself still pending user ratification |
| `ToastHistory` scope vs §9's letter (ruled 2026-08-09 at the P4 exit drain) | Keep recording confirm-class entries (`confirm`/`return_prompt`/inputlist-class) to scrollback history alongside the sticky and transient rows, and amend §9's routing table to say so | Narrow the recorder to only what §9's routing table listed: a history that silently omits the confirm prompt the user just answered is the surprising outcome for anyone coming from nvim's `:messages`, and painless migration is the tie-breaker. Coordinator ruling, reported to the user |
| Browser pane engine (§15.1) | CDP-driven system Chromium via `chromiumoxide`: screencast frames through the native graphics substrate; view owns bindings, hints, theme; browser detected, never bundled | Carbonyl/Carboxyl child process: stalled-upstream Chromium fork, supply-chain risk, UX never view's. Servo embedding: watched as the long-term in-process fit — API unstable and open-web compat incomplete as of 2026-08. Handrolled engine: never |
| C2 fleet source (2026-10-03) | ACP sessions in this process; the list is a mode of the agent window | A fifth NativeSurface: about 250 sites to touch. Cross-process sources: wait on C1 attach |
| Reattach (2026-10, amended 2026-12) | Opt-in detachable sessions on a `--listen` server; named sessions under the state home; remote through an `ssh -L` forward; connect and restart read from raw redraw batches with the restart confirmed by the announced exit, `UiEvent` unchanged | Sessions under the runtime directory: removed at the user's last logout, leaving a running editor nothing can reach. A TCP listener: exposes the editor to the host's other users |
| Session DVR (2026-10) | Records painted frames and the input beside them; a branch replays the input into a replacement engine on the session's own transport; no registry row (exempt `dvr`). Limits: replay reproduces input and never time, so timers, LSP or async replies and `timeoutlen` chords can diverge; a command a timer or autocmd runs with a recorded verb's name during a replay is absorbed as that verb; a replacement engine that has not taken over within 3 s gets the rest of the replay as plain keys, so a replayed picker query can reach the buffer once; frames painted while scrubbing are not recorded; a clip is watchable and is not branchable in another session | Recording redraw batches and replaying them from 0: O(session) per scrub step and a second model of the engine. Freezing a model snapshot at open: scrub reads frames, so there is no model state to freeze |
| Picture capability (2026-10-11) | `kitty_graphics` is a fifth register row, answered by the kitty graphics query action in the one startup batch; an error reply or silence is `false`, and there is no hint | Reading `TERM`/`TERM_PROGRAM`: an environment variable names the emulator someone configured, and the register takes no variable as the sole oracle. Captures K and O in `docs/terminal-probe-wire-capture.md` show tmux sending nothing for the query, so a session inside tmux shows half-block pictures |
| Picture files (2026-12-04) | `picture_files` is a sixth register row: a second kitty graphics query in the same startup batch transmits a one-pixel picture by temporary file (`t=t`), and `OK` means the terminal reads this machine's files. A live frame is then sent as a file path where it would be megabytes of base64. It is `false` wherever `kitty_graphics` is, and the query is not written inside an ssh login or off unix | Sending every live frame inline: the bytes go through the loop thread's terminal write. Shared memory (`t=s`) is left until a capture on kitty, ghostty and WezTerm says it is needed. The medium follows the protocol text and no capture of it exists yet |
| Picture opens (2026-10-12) | An image opens in view's own image surface, overlay or window, and nvim never loads its bytes; engine-side opens reach the same dispatch | The engine keeping a buffer for the image and view replacing only its paint: a binary buffer nvim cannot show, and a plugin reading it gets bytes, never a picture |
| Media opens (2026-10-12) | The command line, the tree and the picker share one open-dispatch, and mpv takes the loaned terminal with `--vo=kitty` or `--vo=tct` from `kitty_graphics` | A CLI-only handoff: a video selected in the tree or the picker would open as text |

## 19. Risks

| Risk | Mitigation |
|---|---|
| `ext_multigrid` instability | Multigrid is the shipped default from P6; `[engine] single_grid` is the escape hatch to nvim drawing one grid; multigrid oracle-covered before panes shipped; upstream unification (PR #32691) tracked — `single_grid` knob lifespan re-evaluated at each engine-pin bump |
| Agent out-of-band writes (shell tools bypass diff review) | Routed-where-possible + detected-always (§10.1): fs watch, checktime drive, conflict UI; documented honestly |
| Native-wins supersession surprises a user's muscle memory | Every supersession reported (first-run toast + doctor) with the exact per-feature off switch; §13.3 asserts all four states per UI-owning plugin |
| Blocked engine (sync Lua) still blocks editing | UI stays live with honest busy state + interrupt; positioning stays honest about it; strangler reduces exposure over time |
| nvim core absorbing UI polish (0.12 extui) | view's delta is native perf + coherence + native features + AI, not borders; re-audit positioning each nvim release |
| ACP churn (young protocol) | Version-pinned adapter behind a view-ai trait; verify spec at implementation time |
| Perf claim vs engine-bound latency | Budgets measure view overhead separately from engine echo; felt wins (§3.2) don't depend on beating C at editing |
| AI-era fast follower | Front-load the compounding moat (oracle, evidence, published benchmarks) before polish |
