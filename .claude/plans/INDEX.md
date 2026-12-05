# view — Implementation Plan Index

Spec of record: `.claude/specs/2026-07-17-view-design.md`. Plans derive from the
spec; on conflict the spec wins and the plan gets fixed.

| Phase | Plan file | Status |
|---|---|---|
| P0 Repo bootstrap | `2026-07-17-p0-bootstrap.md` | Complete |
| P1 Engine seam | `2026-07-17-p1-engine-seam.md` | Complete (final review approved for merge) |
| P2 Elm core + Surface + tiers + ext layers | `2026-07-18-p2-elm-runtime.md` | Complete (adversarially reviewed, 3 rounds) |
| P3 Oracle + compat suite + bench CI gates | `2026-07-18-p3-oracle-bench-gates.md` (charter: `2026-07-18-p3-p6-charters.md`) | Complete (merged at `4b44791`) |
| P4 Native features + theming | `2026-07-26-p4-native-features.md` (charter: `2026-07-18-p3-p6-charters.md`) | Reviewed (both adversarial rounds folded at `47e14bf`) |
| P5 AI (ACP client, panel, diff review) | `2026-08-09-p5-ai.md` (charter: `2026-07-18-p3-p6-charters.md`; ACP v1 verified against live spec at plan time) | Complete (all 21 tasks through SDD review loops; fable whole-branch review + scoped re-review closed at SHIP 2026-08-21; exit checklist closed per-box with evidence and an Exit record in the plan; conformance 7/7 legs against adapter 0.69.0; live dogfood journaled) |
| P5.5 Invented capabilities — engine supervision | `2026-08-09-p5_5-supervision.md` (charter: spec §9, §17 phase table) | Complete (T1–T7 landed through `ea81e66`, each adversarially reviewed; exit checklist closed 2026-08-14 — ci, oracle + hang schedules, acceptance script, and pristine perf-audit all green, evidence cited per checkbox in the plan) |
| P5.5 Invented capabilities — remote editing (incl. speculative echo) | `2026-08-09-p5_5-remote.md` (charter: spec §9, §5.6, §17 phase table) | Complete (every task through its SDD review loop; fable whole-branch final review 2026-08-17, all findings ruled and closed; F-C re-shape landed `d051993`..`b1a0c55` and the ratio gate recorded/validated in a 2026-08-18 quiet window (`a5be001`); exit checklist closed per-box with evidence in the plan) |
| P5.5 Invented capabilities — session DVR | `2026-08-09-p5_5-dvr.md` (charter: spec §9, §17 phase table) | Superseded by its S5 plan below |
| P5.5 Invented capabilities — key introspector | `2026-08-09-p5_5-introspector.md` (charter: spec §9, §17 phase table) | Drafted (adversarially reviewed, 1 round) |
| P5.5 Invented capabilities — image viewing | `2026-08-09-p5_5-image.md` (charter: spec §9, §17 phase table) | Superseded by its S5 plan below |
| P5.5 Invented capabilities — media playback handoff | `2026-08-09-p5_5-media.md` (charter: spec §9, §17 phase table) | Superseded by its S5 plan below |
| P6 Polish, multigrid, doctor, Windows tier-1 (= v0.1) | `2026-08-21-p6-polish.md` (charter: `2026-07-18-p3-p6-charters.md`; carries P5's four recorded deferrals as starting inputs; all three planning-time open questions user-ruled 2026-08-21) | Planned (2026-08-21; fable-reviewed to SHIP; start-gated on migration integrity, user-ruled) |
| Migration integrity (capability probing, surface ownership, compat evidence, notification surface) | `2026-08-21-migration-integrity.md` (18 tasks + spec amendments in `2026-08-21-migration-integrity-spec-amendments.md`, landing as their own commits ahead of the tasks that rely on them; open question in `…-open-questions.md`; charters: `2026-08-20-migration-integrity-charters.md`; origin: first release-binary dogfood over SSH, 2026-08-20) | Planned (2026-08-21; fable-reviewed, 4 rounds to SHIP; start-gated on P5 completion, user-ruled; fresh session) |
| **Roadmap restructure (one release, dependency-grouped streaks S1–S9)** | `2026-09-04-roadmap-restructure.md` | Binding order from 2026-09-04 (user ruling: no v0.1.0 goalpost, every known feature in the initial release; one streak per session; strict briefs, opus implementers, Fable reviews on screen-level work). Supersedes the phase table's v0.1/v0.2 split for scheduling. |
| S2 Engine lifecycle (roadmap streak) | `2026-09-19-s2-engine-lifecycle.md` | Complete (2026-09-19; every task through its SDD review loop; GHA evidence in `.claude/pending-gha-verification.md`) |
| S3 Tiled UI (roadmap streak) | `2026-09-20-s3-tiled-ui.md` | Design doc SHIP after four Fable review rounds (2026-09-20; ledger `.superpowers/sdd/2026-09-20-s3-tiled-ui/`); key profiles section (S3.5b, user ruling 2026-09-20) folded after three Fable rounds; tasks in progress |
| Charters (reattach persistence: built under `2026-10-03-s5-reattach.md`; agent-fleet attention; theme-switcher interop) | `2026-08-14-post-v01-charters.md` (charter format per `2026-07-18-p3-p6-charters.md`; origin: tmux/herdr/omarchy gap analysis) | Chartered (2026-08-14; adversarially reviewed, 1 round, findings folded) |
| S5 session DVR | `2026-10-03-s5-dvr.md` (supersedes `2026-08-09-p5_5-dvr.md`) | Complete (streak closed 2026-10-10) |
| S5 media handoff and image viewing | `2026-10-03-s5-media-image.md` (supersedes `2026-08-09-p5_5-media.md` and `2026-08-09-p5_5-image.md`) | Built; the zoom matrix remainder is in its section 8 ledger (2026-12-01) |
| S5 agent-fleet attention and theme-switcher interop | `2026-10-03-s5-fleet-theme.md` (charters C2, C3) | Written against afc3d5d1; C2 ruled go 2026-10-03 |
| S5 reattach persistence | `2026-10-03-s5-reattach.md` (charter C1) | Complete (2026-12-04; T1 to T14 committed through `b05b9652`; the reconnect gap is a ledgered shortfall) |
| S6 workspace tiles (remote tree, live frames, media tile, in-pane video, browser tile) | `2026-12-04-s6-workspace-tiles.md` | Written 2026-12-04 against `8b3c6222`; build order B, A, C, D, E |
| S7 setup and support (config audit, `view doctor`, adapter in the bundle, install from artifact, ACP version) | `2026-12-05-s7-setup-support.md` | Written 2026-12-05 against `f9d47f10`; ten units; rulings R1 (what ships with the adapter) and R2 (first tag) open, neither blocks |

Policy: each pending plan is written when its phase starts, against the real
interfaces produced by the previous phase, using the same task format as P0/P1
(bite-sized TDD tasks, complete code in steps, no placeholders). Writing them
earlier would mean inventing signatures that P1–P3 haven't produced yet.

Every phase exit requires: `task ci` clean, phase budgets from spec §3.1
measured where the harness exists, `.claude/known-bugs.md` drained or
explicitly deferred by the user, and a dogfooding note appended to
`.claude/dogfood-journal.md`.

P1 exit: evaluate a repo-local /phase-exit skill (ci + budgets + known-bugs drain + dogfood note) once the budget harness exists.
