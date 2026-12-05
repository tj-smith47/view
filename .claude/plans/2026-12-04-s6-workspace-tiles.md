# S6 — Workspace arc: more tile kinds (2026-12-04)

Charter (roadmap-restructure.md:244-248): "Image tile and media tile on the S3 compositor, remote-tree tile, browser tile over CDP (system Chromium, detected never bundled, `doctor` guides), in-pane mpv. Servo stays a watch."

Every path, line and signature below was read in the tree at `8b3c6222`. Where this plan and the spec disagree, the spec amendments in Unit 0 land first, as S5 did with S1/S2.

## 0. Facts table

| # | Fact | Where | Consequence for S6 |
|---|---|---|---|
| F1 | A tile kind is a `NativeSurface` variant: `Tree, Agent, Palette, Notifications, Image`, `COUNT = 5`, `ALL`, `index()`, `id()`, `title()` (`Image` → "Pictures"), `dotted_table()` | `view-core/src/native/geometry.rs:420-520` | Media and browser become `NativeSurface::Media` and `::Browser` (COUNT 7). There is one window per surface (singleton). The remote tree reuses `Tree`. |
| F2 | Every per-surface array is `[_; NativeSurface::COUNT]` (`layouts`, `configured`, `configured_anchor`, `sized`, `generation`, `pending`, `reopen`, `asked`) | `native/placement.rs:18-74`; ring `advance_ring` :291; `windowed()` :232 | Growing COUNT is mechanical but touches every `match` on the surface. S5 T9 did the same move from 4 to 5. |
| F3 | Placement: `SurfacePlacement::{Overlay (default), Windowed}`. Defaults come from `SurfaceLayout::default_for` :585, `default_windowed_anchor` :613 and `default_windowed_size` :627 (Image windowed = 50%) | `geometry.rs:526-641` | New kinds take the same `[ui.surfaces.<id>]` table and the same ring key (`<leader>uw`). |
| F4 | A tile's frame title and segments: `TileKind::Native(NativeSurface)` titles `"{surface}: {name}"`, and `Native(_) => Segments::NONE` | `model/window_status.rs:53-85, 182-183, 220` | The media tile needs its own segments (position, volume, playlist place). The browser tile's name is its page title. |
| F5 | Opening a windowed surface: `open_native_window(model, surface, enter) -> RpcCall::OpenNativeWindow { surface, split, size, generation, enter }`; the reply `Msg::NativeWindowOpened` binds the handle | `update/surfaces.rs:839-867`; `msg.rs:2906`; registry `claim_native_window` :1187, `release_native_window` :1220, `native_window(surface)` :1345 (`grid/registry.rs`) | New kinds reuse this path unchanged. |
| F6 | Closing: `<C-w>q` or nvim taking the window ends in `native_window_closed` :447 → `close_windowed_state` :462 (a per-surface match). Restart reopens through `reopen_after_restart` :543 | `update/surfaces.rs` | New arms are needed in both matches. |
| F7 | Focus: `Focus::Pane(NativeSurface)` is derived from the cursor's grid. Keys route per surface: Image → `sequence_key(.., image::viewer_key)` | `model/overlay.rs:72`; `model.rs:944`; `update/route.rs:286-297, 571-576` | Each new kind adds one route arm and a key table shaped like `IMAGE_VIEW_KEYS`. |
| F8 | The image viewer: `ImageViewState` rides the overlay stack in both placements (`OverlayKind::Image` overlay.rs:185). It is entered via `open_viewer(model, paths)` (`update/image.rs:44`), keyed by `IMAGE_VIEW_KEYS` n/p/q/`<Esc>` (:30) and `viewer_key` (:229), and closed by `close_viewer` (:269) | `native/image_view.rs`, `update/image.rs` | **S6.1's tile is already built** by S5 T9/T10: windowed placement, `<C-w>` chords, resize mode, restart reopen. What remains is evidence, plus the frame substrate the other kinds need. |
| F9 | The surface a picture draws on: `LayerKind::Image(Arc<DecodedImage>)` (`view-surface/src/lib.rs:230`), built by `picture_layer` (`picture.rs:18`) and, windowed, by `panes.rs:357`. It is painted by `paint::image::paint(image, caps, backdrop, area, damage, buf)` (`view-tui/src/paint/image.rs:39`, from `layers.rs:136`) | — | Video and browser frames go through the same painter. |
| F10 | `DecodedImage { id: u32 (24-bit), width, height, rgba: Arc<Vec<u8>> }`. Equality compares the id only. Ids come from the private `view_native::image::next_id` (:285). The JPEG decode `jpeg_rgba` (:424) is private | `view-core/src/model/image.rs:12-27`; `view-native/src/image.rs` | A new frame under a new id makes every placeholder cell repaint. The plan adds `LiveFrame` (equal by stream and sequence), a public id allocator and a public byte decode, each added beside the existing code. |
| F11 | Kitty transmission: `Transmitted::sync(out, shown, cell_px)` runs inside each paint write, ahead of the cells. It sends `a=t,f=32` direct base64 in 4096-byte chunks, deletes ids no longer shown, and has settle nudges at 50/200/650/2000 ms | `view-tui/src/terminal.rs:1209-1213`; `terminal/graphics.rs:33, 158, 454` | A full frame per tick written inside the frame write would block the loop for the duration of the write. Unit A defers it and keeps the stream id stable. |
| F12 | The graphics probe: `QUERY_KITTY_GRAPHICS` (`tiers.rs:124`) is written before the DA1 fence (:476), is a `REGISTER` row (:288), and is refused by `pictures_refused` (:808) or by `env_refuses_pictures` (:560, through tmux and similar). The result is `TermCaps::kitty_graphics` (`model/caps.rs:33`) | — | No probe for the temp-file or shared-memory media: NOT FOUND. Unit A adds one row in the same batch. |
| F13 | The media handoff: the open dispatch (`update/open.rs:15`) sorts paths with `classify`. Media goes to `play()` (:150), which emits `Effect::LendTerminal(TerminalLoan::Media{player, paths, kitty_graphics})`. mpv runs `--vo=kitty` or `--vo=tct` (`view/src/media.rs:243-254`). A missing player gets the notice at `open.rs:172-176` | — | In-pane playback branches in `play()`. The handoff stays as the fallback. |
| F14 | `[media]` is `{ enabled, player }` and defaults to on with `"mpv"` | `view-native/src/config/media.rs:21-47` | It gains `mode`. |
| F15 | A remote session sorts every open as text (`open_kind`, `open.rs:127-134`). `model.remote: Option<String>` is display only (`model.rs:257`) | — | — |
| F16 | **A remote host's files are not listed today: NOT FOUND.** `model.cwd` is the local `current_dir()` (`view/src/main.rs:1272`). `Effect::TreeScan{generation, root}` runs `view_native::tree::fs::scan(&root, &cancel)` locally (`runtime/executor.rs:1071`; `tree/fs.rs:42`). `TreeGitScan` runs local git | — | In a remote session the tree lists **the local machine** and opens a path relative to the far nvim's cwd. That defect is what the remote-tree tile fixes. |
| F17 | An async engine query with a routed reply: `Waiter::BufferList{generation}` via `request_async` (`view-engine/src/handle.rs:132`; `nvim_api.rs:3342-3370`) | — | The far listing follows this shape. |
| F18 | Engine operations cross the `EngineOps` trait (`view/src/engine_ops.rs:30`; impls :421 real, :1107 FakeOps, :1542 SlowOps; `ReplyRecorder` in `clipboard.rs`) | — | A new call is added to all four. |
| F19 | `:View <feature> <verb words…>`: `Msg::FeatureInvoke{feature, verb}` (`msg.rs:278`). The verb carries the trailing words (`keys_invoke` splits them, `invoke.rs:236`). Command-only forms live at `mappings.rs:423`, fixed argument words at :514, exempt features at :821 | — | `:View browser open <url>` fits without a new message. |
| F20 | **No `doctor` command: NOT FOUND.** The CLI has `--print-caps` and no subcommand (`main.rs:150-300`). `remote_guard.rs:14-18` is written "to be absorbed by" a doctor. The README lists `view doctor` under Next (README:187). The roadmap puts doctor in S7 (T13/T14) | — | S6 builds the detection findings and their notices. The doctor rows are an input to S7 (§4.3). |
| F21 | Spawns: `view_proc::spawn_tied_with(command, spawn: fn(&mut Command) -> io::Result<Child>)` (`view-proc/src/lib.rs:183`). Every production spawn site is pinned in `TIED_SPAWN_SITES` (`scripts/check-style.sh:617`) | — | Chromium and libmpv need rows (libmpv is no spawn). |
| F22 | `unsafe_code = "deny"` workspace-wide, with local `#[allow(unsafe_code)]` already in `view/src/media.rs`, `dvr/io.rs`, `view-tui/src/terminal.rs` and `view-engine/src/process.rs`. `libc` is a dependency of `view` on unix | `Cargo.toml` `[workspace.lints.rust]` | The libmpv `dlopen` and the pipe `dup2` live in `view` under local allows. |
| F23 | Dependencies: `serde_json 1.0.150` (view-ai, view-harness) and `base64 0.22/0.23` are in the lock. `tokio` is used by view-ai only and is banned in view-core, view-surface and view-native (`scripts/audit-deps.sh`). `chromiumoxide` and `libloading` are absent | `Cargo.lock` | The CDP client is a thin client over `serde_json` and blocking threads. No tokio, no new crate built. |
| F24 | Bars to hold: `input_path key_to_rpc_p99_us ≤ 100`, `output_path p99_ms ≤ 1.0`, and the AI twins `ai_session_active`/`ai_streaming` holding the same bars with a surface live. The criterion bench is `view-tui/benches/paint_frame.rs` | `view-bench/budgets.toml:53-117` | A tile that streams gets twin cells shaped like the AI twins. |
| F25 | God-file gate: 1000 production lines per file (`scripts/audit-god-files.sh:76`). model.rs, msg.rs, surfaces.rs, paint.rs and executor.rs are all large | — | New code goes in new modules. Run `--counts` before each task. |

## 1. Decisions taken in this plan

1. **Tiles stay singletons.** There is one media tile, one browser tile and one picture tile, each a `NativeSurface`, so placement, the ring, restart reopen and zoom (`<leader>wz`) come for free. Showing several of one kind at once is not chartered.
2. **The browser speaks CDP over `--remote-debugging-pipe`** (NUL-delimited JSON on fds 3 and 4), not `chromiumoxide` over a websocket. No port is ever opened, and neither tokio nor a websocket stack is pulled in. The spec decision row (spec:1251) is amended in Unit 0.
3. **In-pane mpv is libmpv's software render API**, loaded with `dlopen` at run time: detected, never bundled or linked. The spec allows "IPC or libmpv" (spec:1185). §5 explains why no IPC or `--vo` route works.
4. **The remote tree is the tree in a remote session listing the far side**, through the far nvim. A tile in a local session browsing an arbitrary host needs a second engine; it is listed under Rulings (§9).
5. **The rule "only view-engine speaks RPC" is read as nvim msgpack-RPC.** CDP and libmpv are child-process and library I/O owned by the `view` bin, like `media.rs` today. Unit 0 states this in the spec.

## 2. User-facing design

### 2.1 Image tile (S6.1): built, with frames added

```toml
[image]
enabled = true            # derived default
[ui.surfaces.image]
placement = "windowed"    # default "overlay"; <leader>uw cycles every surface
anchor = "right"          # windowed default
size = 50                 # windowed default
```

| Form | What you see |
|---|---|
| `view shot.png`, tree `<CR>`, picker `<CR>` | The picture in a framed tile titled `Pictures: shot.png`, beside your code |
| `<C-w>h/l`, `Super+h/l`, or a click | Focus moves in or out, as with any tile (S3 chords) |
| `<C-w>m` then `h`/`l`, or a border drag | Resize; the picture refits |
| `<leader>wz` | Zoom the tile; again to restore |
| `n` / `p`, `q`, `<Esc>` | Unchanged (`IMAGE_VIEW_KEYS`) |
| No graphics protocol | Half-block cells in the same tile (`kitty_graphics = false`) |

### 2.2 Media tile (S6.2) and in-pane video (S6.5)

```toml
[media]
enabled = true
player = "mpv"
mode = "auto"      # "auto" | "pane" | "handoff". auto = pane when libmpv loads
                   # and player is the default "mpv"; handoff otherwise
[ui.surfaces.media]
placement = "windowed"   # default "overlay"
anchor = "right"
size = 50
```

| Form | What you see |
|---|---|
| `view talk.mp4`, tree or picker on a video | A `Media: talk.mp4` tile showing the video. Audio plays through libmpv. The bottom edge reads `▶ 01:23 / 04:56 · vol 80% · 1/2` |
| `view song.flac` | The same tile showing cover art when the file has some, otherwise a blank tile with the status line |
| `<Space>` pause · `←`/`→` 5 s · `↑`/`↓` 60 s · `9`/`0` volume · `m` mute | mpv's own default keys |
| `n` / `p` (also `>` / `<`) | Next or previous item of the open, as the picture viewer's `n`/`p`. mpv's `p` = pause is deliberately not mirrored |
| `q` stop and close · `<Esc>` back to the previous window | As `IMAGE_VIEW_KEYS` |
| Focus, resize, zoom, `<C-w>q` | As any tile |
| No graphics protocol | Half-block video in the tile at a lower frame rate |
| No libmpv, or `mode = "handoff"` | Today's full-terminal mpv handoff. A one-time notice: "in-pane playback needs libmpv; playing full screen (set [media] mode)" |

Until S6.5 lands, `auto` keeps sending video to the handoff and puts audio in the tile. No half-drawn video ever ships.

### 2.3 Remote-tree tile (S6.3)

No new keys or config. In `view --remote host:~/app`, `<leader>e` opens the tree titled `Tree: host:~/app` and lists the far host's files. In a git work tree, files git ignores are left out and the git status colours come from the far side. `<CR>` opens the file in the far nvim. Placement, focus, resize and close are the tree's (`[ui.surfaces.tree]`). Pictures and videos in a remote tree open as text, as today (F15). A listing cut at the cap shows a last row `… listing stopped at 20000 entries`.

### 2.4 Browser tile (S6.4)

```toml
[browser]
binary = "chromium"        # optional; derived by the search in §4.2
profile = "ephemeral"      # or "persistent": keeps logins in the state dir
home = "about:blank"
[ui.surfaces.browser]
placement = "windowed"     # default "overlay"
```

| Form | Mirrors |
|---|---|
| `:View browser open https://docs.rs` | `:View ai open` / `:View tree focus` (verb words, F19) |
| `:View browser` (bare) or `:View browser focus` | `:View tree focus` |
| `:View browser close` | `:View ai close` |

Inside the tile (qutebrowser-style, normal mode by default):

| Key | Action |
|---|---|
| `j`/`k`, `<C-d>`/`<C-u>`, `gg`/`G` | Scroll (wheel events), same words as the tree and history lists |
| `f` | Link hints: view draws labels in its own theme; typing a label clicks it |
| `i` | Insert mode: every key goes to the page until `<Esc>` |
| `o` | Open a URL (prompt in the palette) |
| `H` / `L` | Back / forward |
| `r` | Reload |
| `yy` | Copy the URL (existing clipboard route) |
| `q`, `<Esc>` | Close, or leave the tile, as `IMAGE_VIEW_KEYS` |
| Mouse | Click and wheel go to the page at the cell's pixel |

The frame title is the page title and the bottom edge is the URL. With no graphics protocol the page draws in half-blocks; it is readable for layout and not for text, and the notice says so once. When Chromium is absent: "no Chromium-family browser found; install chromium or set [browser] binary". When view runs as root: "Chromium will not run sandboxed as root, and view will not turn its sandbox off".

## 3. Tasks

Conventions: each **Unit** is one or more commits, each through one `nice -n 15 task commit PATHS="…"`. Checks are focused: `task test-focus -- -p <crate> --lib <filter>` or `-p <crate> --test <bin>`, never the workspace. The crate direction is core ← surface ← {native, ai}. view-tui alone writes to the terminal, view-engine alone talks to nvim, view-core stays pure, and the loop never awaits.

### Unit 0: Spec amendments (docs, `task commit:quick`)

- Amend spec §15.1 and decision rows 1248/1251: CDP over the pipe, not chromiumoxide; libmpv via dlopen; the remote tree read through the far nvim; the "RPC = nvim msgpack-RPC" reading.
- Amend row 835: "composited in-pane playback, handoff as fallback".
- Add the capability-register row for the graphics medium (F12) when A3 lands.
- Add an INDEX.md row for this plan.

### Unit A: Live-frame substrate and image-tile evidence (S6.1)

**A1 (view-core). `LiveFrame`.**
- Failing test: `a_live_frame_equals_by_stream_and_seq_not_pixels` in `view-core/src/model/live.rs` (new).
- Change: `pub struct LiveFrame { pub stream: u32, pub seq: u64, pub image: Arc<DecodedImage> }`, `#[non_exhaustive]`, with `PartialEq` on `(stream, seq)` and `LiveFrame::new(stream, seq, image)`.
- Check: `-p view-core --lib model::live`.

**A2 (view-surface). `LayerKind::Live(LiveFrame)`.**
- Failing test: `a_new_live_frame_seq_invalidates_the_cached_surface` in `view-surface/src/cache.rs` tests.
- Change: add the variant beside `Image` (lib.rs:230) and a `kind_name` arm (cache.rs:464). Add `pub fn live_layer(model, frame: &LiveFrame, area: Rect) -> Option<Layer>` in `picture.rs`, reusing `fit_picture`.
- Check: `-p view-surface --lib cache`.

**A3 (view-tui). Paint and transmit live frames.**
- Failing tests in `view-tui/src/terminal/graphics.rs` tests:
  - `a_live_frame_with_a_new_seq_is_sent_again_under_the_same_id`
  - `placeholder_cells_do_not_change_between_live_frames`
  - `half_block_live_frames_repaint_the_tile_rows_only`
- Change: a `layers.rs` arm calling `image::paint` with the frame's image. Placeholders use `frame.stream` as the id, so the cells are stable. `Transmitted::sync` keys on `(id, seq)` and re-transmits a held id whose seq advanced. Which re-send form the terminal honours (same-id `a=t` vs `a=f` frame edit) comes from the spike below.
- Spike first (cap only, no code kept): record kitty, ghostty and WezTerm (mbp) behaviour for (a) a same-id re-`a=t` and (b) `a=f,r=1` against a standing virtual placement, plus (c) `t=t` temp-file and `t=s` shm acceptance through `scripts/capture-terminal-probe.sh`. Write it to `docs/live-frames-wire-capture.md`.
- If (c) holds locally, add a `graphics_medium` probe row in the same pre-DA1 batch (`tiers.rs` REGISTER becomes `[_; 6]`), with tests `scan_replies_reads_a_temp_file_medium_ok` and `the_medium_query_precedes_the_da1_fence`. The existing register tests then cover the new row (`every_termcaps_field_has_a_register_row`, `the_full_tier_answers_every_capability_view_tui_probes_for` in `view-oracle/src/pty.rs`).
- Checks: `-p view-tui --lib terminal::graphics`, `-p view-tui --lib tiers`.
- Not verified: tmux passthrough (the probe already refuses pictures there).

**A4 (view-tui). A live transmit never rides a key's frame.**
- Failing test: `a_pending_live_transmit_waits_out_a_frame_carrying_grid_damage` in `terminal.rs` tests.
- Change: in `Term::draw` (around :1209), when grid damage is non-empty and a live id's seq advanced on the direct medium, hold that id's transmit for the next frame. Latest wins: an older held frame is dropped. On a paint with no grid damage the transmit goes out.
- Check: `-p view-tui --lib terminal`.
- Perf statement owed: key frames carry no frame bytes; the frame lags at most one tick.

**A5 (view-native). Public id and byte decode, added beside.**
- Failing tests: `fresh_ids_never_repeat_the_decoders_ids` and `decode_jpeg_bytes_matches_a_file_decode` in `view-native/src/image.rs`.
- Change: `pub fn fresh_id() -> u32` (shares `next_id`'s counter) and `pub fn decode_jpeg_bytes(bytes: &[u8], cancelled: impl Fn() -> bool) -> Result<DecodedImage, DecodeError>` over the private `jpeg_rgba`.
- Check: `-p view-native --lib image`.

**A6 (view-oracle, view-core). Image-tile evidence.**
- Failing tests:
  - `a_windowed_picture_is_a_framed_tile_titled_pictures` in `view-oracle/tests/native_overlay_goldens.rs`, `panes = "tiles"` and `"nvim"` legs.
  - `closing_the_picture_tile_with_c_w_q_closes_the_viewer` in `view-core/src/update/image/tests.rs`.
- Production change: none expected. A failing golden is a fix in this task.
- Checks: `-p view-oracle --test native_overlay_goldens windowed_picture`, `-p view-core --lib update::image`.

Commits: A1+A2 (`feat(surface): a live frame layer that repaints by sequence`), A3+A5 (`feat(tui): live frames keep their placement and resend in place`), A4 (`perf(tui): a frame's pixels never delay a key's echo`), A6 (`test: the picture tile as a tile`).

### Unit B: Remote-tree tile (S6.3)

**B1 (view-core, view-native). One listing order, added beside.**
- Failing test: `entries_from_paths_orders_as_the_local_scan` in `view-core/src/native/tree.rs`.
- Change: `pub fn entries_from_paths(paths: Vec<(PathBuf, bool)>, cap: usize) -> (Vec<TreeEntry>, bool)`, which sorts folders first, case-insensitively, depth-first, and returns `truncated`. Directories are derived from the file paths. `view-native/src/tree/fs.rs` moves its comparator here in the same commit; it is an intra-crate caller, with the public `scan` unchanged.
- Checks: `-p view-core --lib native::tree`, `-p view-native --lib tree::fs`.

**B2 (view-engine). The far listing.**
- Failing tests in `view-engine/tests/far_tree.rs` (new; a local nvim stands in for the far one, since the chunk is identical):
  - `far_tree_lists_a_git_work_tree_without_ignored_files`
  - `far_tree_outside_git_stops_at_the_cap`
  - `far_tree_status_reports_porcelain_v2`
  - `the_far_listing_never_blocks_typing`, in which a key sent mid-listing is answered before the listing.
- Change, in `nvim_api/far_tree.rs` (new):
  - `FAR_TREE_CHUNK` runs `vim.system({'git','--no-optional-locks','-C',root,'ls-files','-z','--cached','--others','--exclude-standard'}, {timeout=…}, on_exit)` when inside a work tree, and otherwise `find root -mindepth 1 -print0` bounded by the cap. It returns at once and `rpcnotify`s `view_bridge`/`far_tree` with `{generation, root, paths, truncated}`. `root` is `vim.fn.getcwd()` when the request names none.
  - `FAR_GIT_CHUNK` does the same for `status --porcelain=v2 -z`.
  - `impl EngineHandle { pub fn list_far_tree(&self, generation: u64, root: &str) -> Result<(), EngineError>; pub fn far_git_status(&self, generation: u64, root: &str) -> Result<(), EngineError>; }`
  - Notify decode routes `Msg::FarTreeListing { generation, root: String, paths: Vec<(String, bool)>, truncated: bool }` and `Msg::TreeGitResult` (existing).
  - `view-oracle/tests/git_locks.rs` must stay green, since both git literals carry the flag.
- Check: `-p view-engine --test far_tree`.
- Not verified: a real sshd (the stub relay is used, as S5 W7 was).

**B3 (view-core). The tree asks the engine in a remote session.**
- Failing tests in `view-core/src/update/tests.rs`, or better a new `update/tree_far/tests.rs`:
  - `a_remote_session_tree_asks_the_engine_for_its_listing`
  - `a_local_session_tree_still_scans_locally`
  - `a_far_listing_for_a_stale_generation_is_dropped`
  - `the_far_tree_is_titled_with_the_host_and_root`
- Change: `RpcCall::ListFarTree { generation: u64, root: String }` and `RpcCall::FarGitStatus { generation, root }` beside `OpenPicked`. `open_tree_state` (surfaces.rs:877) and the git refresh pick the RPC when `model.remote.is_some()`. `Msg::FarTreeListing` → `TreeState::apply_scan(generation, entries_from_paths(..))` and records the far root for the title.
- Check: `-p view-core --lib update::tree_far`.

**B4 (view). Executor and `EngineOps`.**
- Failing test: `a_far_tree_call_reaches_the_engine` in `runtime/executor.rs` tests.
- Change: `fn list_far_tree(&self, generation: u64, root: &str) -> Result<(), EngineError>` and `fn far_git_status(..)` on `EngineOps`, in all four impls (F18).
- Check: `-p view --lib runtime::executor`.

**B5 (acceptance).**
- Failing test: `the_tree_in_a_remote_session_lists_the_far_side` in `view-oracle/tests/remote_tree.rs` (new; stub ssh relay from `view-oracle/src/remote.rs`, far root a scratch repo distinct from the local cwd).
- Capture under the user's config: `view --remote <host>:<repo>` with `<leader>e`.

Commits: B1 (`refactor(tree): one listing order for local and far trees`), B2 (`feat(engine): list a far host's files without blocking the editor`), B3+B4+B5 (`fix: the tree in a remote session lists the remote host's files`).

### Unit C: Media tile, audio and controls (S6.2)

**C1 (view-core). `NativeSurface::Media`.**
- Failing tests: extend `every_surface_round_trips_its_id` and the placement ring tests in `native/placement.rs` to COUNT 6, and add `media_takes_the_right_edge_windowed_by_default`.
- Change: the variant, `id "media"`, `title "Media"`, table `ui.surfaces.media`, and the match arms (F1-F6). Resolve arrays and README "all five" prose in `view-native/src/config/surfaces.rs` and `resolve.rs`.
- Checks: `-p view-core --lib native::placement`, `-p view-native --lib config`.

**C2 (view-native). `[media] mode`.**
- Failing tests: `media_mode_auto_is_the_default` and `an_unknown_media_mode_is_set_aside_with_a_notice` in `config/media.rs`.
- Change: `MediaTable.mode: Option<String>`, `MediaConfig.mode: MediaMode { Auto, Pane, Handoff }`, `VIEW_MEDIA_MODE` env layer, and `OpenConfig.media_mode` in `view-core/src/native/open.rs`.
- Check: `-p view-native --lib config::media`.

**C3 (view-core). Media state, keys, dispatch.**
- Failing tests in `update/media/tests.rs` (new):
  - `opening_audio_in_pane_mode_opens_the_media_tile`
  - `handoff_mode_still_lends_the_terminal`
  - `every_documented_media_key_answers_a_real_keystroke`
  - `a_stale_status_is_dropped`
  - `media_ended_closes_the_tile_and_notices_a_failure`
  - `video_stays_on_the_handoff_until_frames_are_on`, a guard removed in D2.
- Change:
  - `native/media_view.rs`: `MediaViewState { generation, paths, status: Option<MediaStatus>, frame: Option<LiveFrame> }` and `MediaStatus { title, position_ms, duration_ms, paused, volume, muted, index, count }`.
  - `OverlayKind::Media(MediaViewState)`.
  - `update/media.rs`: `MEDIA_KEYS` (§2.2), `open_media(model, paths) -> Vec<Effect>`, `media_key`, `close_media`.
  - `Effect::Media(MediaCall)` with `MediaCall::{Start { generation, paths, px: (u32, u32) }, Command { generation, cmd: MediaCommand }, Resize { generation, px }, Stop { generation }}`.
  - `Msg::MediaStatus { generation, status }`, `Msg::MediaFrame { generation, frame: LiveFrame }`, `Msg::MediaEnded { generation, outcome: LoanOutcome }`.
  - `play()` (open.rs:150) branches on the mode resolved against `model.media_pane_available`, a bool set once at startup from the loader probe.
  - The route arm `Focus::Pane(NativeSurface::Media)` sits beside route.rs:296 and :571, and `close_windowed_state` and `reopen_after_restart` gain arms.
- Check: `-p view-core --lib update::media`.

**C4 (view). libmpv loader and worker.**
- Failing tests in `view/src/media/pane.rs` (new):
  - `a_missing_libmpv_reads_as_unavailable` (injected library name list)
  - `a_command_maps_to_mpv_command_args`
- Live test, skipped with a reason when libmpv is absent: `libmpv_plays_a_fixture_and_reports_position` in `view/tests/media_pane.rs`.
- Change:
  - `#[allow(unsafe_code)]` FFI over `dlopen` for `libmpv.so.2`/`libmpv.so` (Linux) and `libmpv.2.dylib` in `/opt/homebrew/lib`, `/usr/local/lib` and on the loader path (macOS). Twelve symbols: create, set_option_string, initialize, command, observe_property, wait_event, get_property, terminate_destroy, and render_context_create/set_update_callback/render/free.
  - Options are forced to `vo=libmpv`, `terminal=no`, `input-default-bindings=no`, `osc=no` and `config=yes` (the user's mpv.conf still applies).
  - A worker thread per run: `wait_event` produces `Msg::MediaStatus`, and the end of the run produces `Msg::MediaEnded`.
  - `pub(crate) fn available() -> bool`, `pub(crate) fn start(paths, px, tx) -> Result<PaneRun, PaneError>`, `impl PaneRun { fn command(&self, MediaCommand); fn resize(&self, px); }`, and `Drop` stops it. The executor arm sends on a channel and never blocks.
- Checks: `-p view --lib media::pane`, `-p view --test media_pane`.
- Not verified: Windows (libmpv-2.dll), which goes to S8.

**C5 (view-core, view-tui). Status in the tile's bottom edge.**
- Failing tests: `a_media_tile_carries_position_volume_and_place` in `model/window_status.rs` tests, plus a golden `a_media_tile_frame_under_tiles` in `native_overlay_goldens.rs`.
- Change: `Segments.media: bool` for `Native(Media)`, painted from `MediaStatus`.
- Checks: those two test binaries.

Commits: C1+C2 (`feat(config): a media surface and [media] mode`), C3+C4+C5 (`feat(media): audio plays in a tile with mpv's keys`).

### Unit D: In-pane video (S6.5)

**D1 (view). Software render to live frames.**
- Failing tests: `a_render_tick_builds_a_live_frame_at_tile_pixels` and `frames_above_the_cap_are_dropped_latest_wins` in `media/pane.rs`. Live: `libmpv_video_frames_reach_the_loop` in `view/tests/media_pane.rs`.
- Change: the render update callback wakes a render thread, which calls `mpv_render_context_render` (SW, `rgb0`, stride width×4) into a reused buffer at the tile's pixel size (cells × `graphics::cell_pixels`, or the assumed 10×20). Alpha is set and the thread sends `Msg::MediaFrame` with a `LiveFrame { stream: fresh_id() fixed per run, seq += 1 }`. The cap is derived: 30 fps when `kitty_graphics` is on with a temp-file or shm medium, 12 otherwise.
- Check: `-p view --lib media::pane`.

**D2 (view-core, view-surface). Draw the frame in the tile and lift the C3 guard.**
- Failing tests: `video_opens_in_the_media_tile_when_frames_are_on` (C3's guard test inverted) and a pane golden `a_media_tile_shows_its_frame_half_block` (fake frame).
- Change: the `panes.rs:357` arm for `Media` builds `LayerKind::Live`.
- Checks: `-p view-core --lib update::media`, `-p view-oracle --test native_overlay_goldens media_tile`.

**D3 (view-bench). Hold the bars with a tile streaming.**
- Failing tests: the cells `live_tile_input` (`key_to_rpc_p99_us ≤ 100`) and `live_tile_output` (`p99_ms ≤ 1.0`) in `budgets.toml`, shaped like `ai_session_active`/`ai_streaming`. A stub producer (`VIEW_LIVE_STUB_FPS`, as `VIEW_AI_STUB_*` today) drives 30 fps frames into the media tile, so the cell measures view and not mpv. Add the criterion `paint_frame_live_tile` (120×40 half-block tile) in `view-tui/benches/paint_frame.rs`.
- Check: the cell's harness unit test only. Measurement waits for a quiet-host window (CLAUDE.md lock protocol).

Commit: D1+D2+D3 (`feat(media): video plays inside its tile`, perf statement in the body).

### Unit E: Browser tile (S6.4)

**E1 (view-native). Detection.**
- Failing tests in `view-native/src/browser/detect.rs` (new):
  - `the_first_chromium_family_name_on_path_wins` (fake PATH directories)
  - `a_configured_binary_is_used_as_named`
  - `macos_app_bundles_are_found` (injected root)
  - `root_without_sandbox_is_refused`
- Change: `pub enum Detection { Found(PathBuf), Absent { searched: Vec<String> }, Refused(&'static str) }`, `pub fn detect(configured: Option<&Path>, path_var: Option<&OsStr>, roots: &[&Path], euid_is_root: bool) -> Detection`, and `pub fn notice(&Detection) -> Option<String>`. The PATH search re-implements the 20-line `locate` (`on_path.rs:54` is `pub(crate)` in the bin); otherwise it would be lifted to view-native in the same commit (add-beside, switch the bin's two callers).
- Check: `-p view-native --lib browser::detect`.

**E2 (view-native). CDP messages and input mapping (pure).**
- Failing tests in `browser/cdp.rs`:
  - `a_command_serialises_with_id_and_session`
  - `a_screencast_frame_parses_and_decodes`
  - `key_notation_maps_to_dispatch_key_event` (letters, `<CR>`, `<BS>`, `<C-a>`, arrows, text)
  - `cell_to_css_pixel_mapping_honours_scale`
- Change: `pub fn encode(id: u64, session: Option<&str>, method: &str, params: serde_json::Value) -> Vec<u8>` (NUL-terminated), `pub fn decode(bytes: &[u8]) -> Result<Incoming, CdpError>`, `pub fn key_events(notation: &str) -> Vec<serde_json::Value>`, and `pub fn mouse_at(cell: (u16, u16), cell_px: (u32, u32), button, kind) -> serde_json::Value`. `serde_json` and `base64` are added to view-native; both are already in the lock (audit-deps unaffected).
- Check: `-p view-native --lib browser::cdp`.

**E3 (view-core). Surface, state, keys, commands, URL policy.**
- Failing tests in `update/browser/tests.rs` (new):
  - `view_browser_open_with_a_url_opens_the_tile`
  - `a_bare_word_becomes_https`
  - `javascript_file_chrome_and_devtools_urls_are_refused`
  - `i_enters_insert_and_esc_leaves_it`
  - `insert_mode_forwards_every_key_but_esc`
  - `every_documented_browser_key_answers_a_real_keystroke`
  - `a_stale_frame_is_dropped`
- Change:
  - `NativeSurface::Browser` (COUNT 7, all arms as C1).
  - `native/browser_view.rs`: `BrowserState { generation, url, title, mode: BrowseMode { Normal, Insert, Hints(HintState) }, frame: Option<LiveFrame> }` and `pub fn admit_url(input: &str) -> Result<String, UrlRefusal>`.
  - `update/browser.rs`: `BROWSER_KEYS` and `browser_key`.
  - `Effect::Browser(BrowserCall)` with `BrowserCall::{Start { generation, url, px }, Navigate { generation, url }, Key { generation, notation }, Mouse { .. }, Scroll { .. }, History(i8), Reload, Resize { px }, Hints, Stop }`.
  - `Msg::BrowserFrame { generation, frame }`, `Msg::BrowserPage { generation, url, title }`, `Msg::BrowserEnded { generation, reason }`.
  - `COMMAND_ONLY_FORMS` gains browser open/focus/close (mappings.rs:423), and `REGISTRY_EXEMPT_FEATURES` gains `browser` with off switch `browser.enabled = false`.
- Check: `-p view-core --lib update::browser`.

**E4 (view). Chromium child over pipes.**
- Failing tests in `view/tests/browser_pipe.rs`, against `fake-cdp`, a test bin in `view-test-support` that answers on fds 3/4 and emits two screencast frames:
  - `the_browser_starts_with_a_private_profile_and_no_port` (asserts argv has `--remote-debugging-pipe`, no `--remote-debugging-port`, no `--no-sandbox`, and a 0700 profile directory)
  - `frames_are_acked_only_after_delivery`
  - `closing_the_tile_ends_the_child_and_removes_an_ephemeral_profile`
  - `a_dead_browser_reports_ended`
- Change, in `view/src/browser.rs` (new):
  - The spawn goes through `view_proc::spawn_tied_with(cmd, spawn_with_pipes)`, where `spawn_with_pipes` (`#[allow(unsafe_code)]`, unix) `dup2`s the two `rustix::pipe` ends to fds 3 and 4 in `pre_exec`.
  - argv: `--headless=new --remote-debugging-pipe --user-data-dir=<dir> --no-first-run --no-default-browser-check --deny-permission-prompts --window-size=W,H about:blank`.
  - A writer thread and a reader thread. On attach: `Target.createTarget`, `Target.attachToTarget{flatten:true}`, `Emulation.setDeviceMetricsOverride` at tile pixels, `Browser.setDownloadBehavior{deny}` and `Page.startScreencast{format:"jpeg", quality:70, maxWidth, maxHeight}`.
  - Each frame is decoded with `decode_jpeg_bytes` and sent as `Msg::BrowserFrame`. `Page.screencastFrameAck` is sent after the send succeeds, which gives backpressure with latest-wins.
  - Add a `TIED_SPAWN_SITES` row: `crates/view/src/browser.rs 1 the browser, tied, ended and reaped when its tile closes`.
- Check: `-p view --test browser_pipe`.
- Not verified: Windows pipes (`--remote-debugging-io-pipes`), which go to S8. Snap-confined Chromium inheriting fds 3/4 is a named risk; capture on Ubuntu or record as refused.

**E5 (view-native, view-core, view-tui). Link hints owned by view.**
- Failing tests: `hint_labels_are_home_row_and_prefix_free` (`view-core/src/native/browser_view.rs`), `typing_a_label_clicks_its_centre`, and `the_hint_script_runs_in_an_isolated_world` (`view/tests/browser_pipe.rs`, against fake-cdp).
- Change: `Page.createIsolatedWorld`, then `Runtime.evaluate` of a script that returns visible clickable rects and never touches the DOM. view draws the labels as cells over the tile in the theme's accent, and a typed label becomes `Input.dispatchMouseEvent` at the rect centre.
- Checks: those binaries.

**E6 (view). Theme and capture.**
- Failing test: `a_light_theme_asks_for_prefers_color_scheme_light` (fake-cdp records `Emulation.setEmulatedMedia`).
- Capture with real Chromium on the mbp, as non-root: open, scroll, `f` hint, insert into a search box, back, close.

Commits: E1+E2 (`feat(browser): find Chromium and speak its protocol`), E3+E4 (`feat(browser): a web page in a tile, driven by vim keys`), E5+E6 (`feat(browser): link hints and theme-aware pages`).

## 4. Browser specifics

### 4.1 Smallest honest version

E1 to E4: a page drawn from screencast frames through the live-frame path, with keys, clicks and scroll forwarded, URL open, history, reload and close. Hints (E5) and theme (E6) complete the spec's §15.1 row and are planned, not cut.

### 4.2 Detection

- **Linux:** `[browser] binary` if set. Otherwise the first found on PATH of `chromium`, `chromium-browser`, `google-chrome-stable`, `google-chrome`, `brave-browser`, `microsoft-edge-stable`.
- **macOS:** the same PATH search, then `/Applications/{Chromium,Google Chrome,Brave Browser,Microsoft Edge}.app/Contents/MacOS/<name>` and the same under `~/Applications`.
- Nothing is ever downloaded.

### 4.3 What doctor says (S7 input)

`doctor` does not exist (F20). S6 ships `browser::detect::Detection` and its notice text (and `media::pane::available()` for libmpv). The S7 doctor plan takes them as rows:

- `browser   chromium   /usr/bin/chromium`
- `browser   absent     searched chromium, chromium-browser, …; install chromium or set [browser] binary`
- `browser   refused    running as root: Chromium needs its sandbox`
- `libmpv    found|absent (in-pane playback falls back to full screen)`

Until then, the notice raised on `:View browser open` carries the same words.

### 4.4 Security posture

- **No debugging port.** CDP runs over an inherited pipe pair. Nothing listens on any address, routable or loopback.
- **Origins.** Only `http`, `https` and `about:blank` are admitted, from typed input or `[browser] home`. `file:`, `javascript:`, `data:`, `chrome:` and `devtools:` are refused by `admit_url`. A page can still navigate itself anywhere on the web, which is what a browser does.
- **Profile.** `ephemeral` (default) is a fresh 0700 directory under view's state home, `browser/run-<random>/`, holding a lock file the running view keeps locked. It is removed when the tile closes, and a start sweeps any `run-*` folder whose lock no view holds. `persistent` uses `<state>/view/browser/profile` (0700), opt-in, and keeps cookies.
- **Sandbox.** It is never disabled. As root view refuses rather than pass `--no-sandbox`.
- **Permissions and downloads.** Permission prompts are denied and downloads are denied.
- **Page isolation.** Hint scripts run in an isolated world and read only. No agent or plugin can drive the browser: the feature has no RPC surface.

Risks, plainly:
- view now launches a full web engine. Every Chromium vulnerability is reachable through pages a person opens.
- A persistent profile stores session cookies on disk.
- Snap or Flatpak packaging may not pass fds 3/4.
- Half-block rendering makes text unreadable on terminals without graphics.
- Frame bandwidth over ssh is high (Unit A's medium; ledger).
- This host runs as root, so browser captures happen on the mbp.

## 5. In-pane mpv vs the handoff

| | Handoff (S5, kept) | In-pane (S6.2/S6.5) |
|---|---|---|
| Who owns the terminal | mpv, full screen, terminal lent | view. mpv never writes to the tty |
| Route | `mpv --vo=kitty\|tct` child (media.rs:243) | libmpv in-process via dlopen, SW render API producing RGBA, sent as `LiveFrame`s into the tile |
| Control | mpv's own keys on the tty | view's `MEDIA_KEYS`, translated to `mpv_command` |
| Audio | mpv | libmpv (the same mpv) |
| Editor while playing | hidden | live beside the tile |

Rejected routes:
- `--vo=kitty`/`tct` with stdout piped and relayed: mpv's terminal VOs size themselves from the tty, so a pipe defeats them. Relaying its escape stream would also mean parsing and re-addressing another program's output inside view's frame.
- `--o=-` rawvideo: encode mode is not real time and plays no audio.
- `--vo=image`: one file per frame.

The fallback is the handoff, selected by `mode = "handoff"`, by an absent libmpv, or by a non-default `player`.

## 6. Latency

| Path | Change | Held by |
|---|---|---|
| Key dispatch | +1 route arm each for Media and Browser (`route.rs:296`, :571). Browser insert mode turns a key into a channel send with no RPC. Engine-focused keys are unchanged | `input_path` ≤ 100 µs (existing); new `live_tile_input` ≤ 100 µs with a tile streaming at 30 fps; `update_key` micro-bench (`task bench-micro`) |
| Grid apply | None. The far listing arrives as a `Msg`, not grid data | `grid_apply` micro-bench unchanged |
| Paint | Live frames: placeholders stay stable on kitty and only the pixels move. Half-block repaints the tile rows per frame. Transmits are deferred off frames that carry grid damage (A4) | `output_path` ≤ 1.0 ms; new `live_tile_output` ≤ 1.0 ms; criterion `paint_frame_live_tile` (diagnostic) |
| Startup | At most one more query in the pre-DA1 batch (A3), with no added round trip | `first_paint` rows unchanged |

Goes to the performance-and-stability ledger as tuning, not this streak:
- fps caps per medium
- `f=100` PNG over ssh versus raw
- shm versus temp file
- JPEG decode cost on large tiles
- screencast quality and size versus bandwidth

## 7. Build order

1. **Unit B, remote tree.** It fixes a defect a person hits today (the tree in a remote session shows the wrong machine). It is the smallest unit, needs no graphics and gates on nothing.
2. **Unit A, substrate and image-tile evidence.** Every later kind depends on it, and it closes S6.1.
3. **Unit C, media tile with audio.** Music and podcasts play beside code. Video keeps the handoff, so nothing is half-shown.
4. **Unit D, in-pane video.** It lifts C's guard. It is cut cleanly from C because until D lands video still plays, full screen.
5. **Unit E, browser.** The largest risk (a new child protocol and security surface), so it comes last but is not dropped. E5/E6 can land as a later commit without a half-feature: E1-E4 is a usable browser driven by click and insert mode.

Servo stays a watch, with no task.

## 8. Exit

- **Captures under the user's config**, one per kind:
  - picture tile beside code (tiles and nvim looks)
  - remote tree on a real host
  - audio tile
  - video tile on kitty and on a terminal without graphics
  - browser on the mbp (open, hint, insert, back)
  - a 263×88 recorder replay of each tile placed and resized
  - the user's Termius pass for the streak
- **README rows**, under Features, replacing "Panes for anything" in Next:
  - **Another machine's files.** In `view --remote`, the tree lists the remote machine's files and opens them there.
  - **Music and videos in a pane.** A video or a song plays in a pane beside your code, with mpv's keys. Without libmpv, mpv takes the whole screen as before.
  - **A web page in a pane.** `:View browser open docs.rs` shows the page beside your code. Scroll with `j`/`k`, press `f` to pick a link, `i` to type into the page. Uses the Chromium you already have.
  - The "Videos in mpv" row is reworded to the pane-first behaviour.
- **Docs:**
  - `docs/tiled-ui.md` gains a "Tile kinds" section.
  - New `docs/browser.md` (keys, detection, security posture, profile).
  - Wire captures `docs/live-frames-wire-capture.md`, `docs/cdp-pipe-wire-capture.md` and `docs/far-tree-wire-capture.md`.
  - `docs/keymaps.md` and `docs/cheatsheet.md` rows from `MEDIA_KEYS` and `BROWSER_KEYS`.
  - `docs/performance.md` gets the two live-tile cells (and their words in `scripts/lib/moment-grading.sh`).

## 9. Rulings needed

1. Remote-tree scope: this plan builds "the tree in a remote session lists the far host". A tile browsing an arbitrary host from a local session needs a second engine, so this plan leaves it out until ruled.
2. Windows: the browser pipes and libmpv-2.dll are assigned to S8, as reattach's Windows leg was (s5-reattach G7).

## 10. As built (differences from the units above)

- **E1/E2.** CDP and the input mapping live in the `view` crate (`crates/view/src/browser/`), because `scripts/audit-deps.sh` keeps view-native free of `serde_json`. Detection stays in view-native.
- **E3.** `o` types the address on the tile's bottom edge (`BrowseMode::Address`); it never passes through the editor's command line. `BrowserCall::Start`/`Resize` carry `cells` beside `px`; `BrowserCall::Text` carries an insert-mode paste. Bare loopback hosts open over http.
- **E4.** The fake browser is the `browser_pipe` test binary itself (`harness = false`), linked as `chromium`. The spawn goes through `spawn_tied_to_this_process` with a `pre_exec` that puts the pipe ends on fds 3 and 4. The browser leads its own process group. A close sends `Browser.close`, waits up to 1.5 s, then ends the group. A new tab or popup moves the tile to its address when admitted and is closed either way. Windows answers "the browser tile is not available on Windows yet".
- **D3.** The two cells measure the full tier (kitty graphics, temp-file medium, 30 fps). They are committed withdrawn and have never run against a live view.
- **E5/E6.** `BrowseMode::Hints` carries no data; hint state lives in `BrowserState`. `BrowserCall` gains `Hints { generation, request }`, `Click { generation, request, element }`, `HintsEnded`, `Scheme { generation, dark }`, and `Start` carries `dark`. A typed label looks its element up again in the isolated world at click time and clicks nothing when it is gone or covered. Hints search open shadow roots and never iframes. The capture against a real Chromium is still owed.
