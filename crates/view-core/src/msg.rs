//! The runtime loop's message and effect vocabulary. `Msg` is what reaches
//! [`crate::update::update`]; `Effect` is everything it can ask the loop to
//! carry out. The loop's exact call site:
//!
//! ```ignore
//! let msg = match msg_rx.recv() {
//!     Ok(Msg::RedrawReady) => Msg::Redraw(pump.take_damage()),
//!     // a stop describing an engine this session has already replaced is
//!     // dropped here, before anything acts on it
//!     Ok(Msg::EngineStopped { generation, .. }) if generation != engine.generation() => continue,
//!     Ok(Msg::EngineStopped { generation, reason }) => {
//!         let exit = engine.wait_exit();
//!         let verdict = model.supervision.note_engine_leave(exit, engine.handle.leave());
//!         model.fatal_reason = reason.clone();
//!         // a death goes to supervision; an exit the user asked for ends the session
//!         if verdict.recovers() {
//!             Msg::EngineStopped { generation, reason }
//!         } else {
//!             Msg::EngineDown(exit)
//!         }
//!     }
//!     Ok(m) => m,
//!     Err(_) => Msg::EngineDown(ExitInfo { code: None, by_signal: false }),
//! };
//! for eff in update(&mut model, msg) { /* executor, never blocks */ }
//! ```
use std::time::Duration;

use crate::events::UiEvent;
use crate::grid::registry::GridId;
use crate::model::MessageId;
use crate::native::ai_event::{AgentId, AiCommand, AiEvent};
use crate::native::mappings::{MappingClaim, MappingSpec};
use crate::native::picker::{PickerItem, Source};

mod browser;
mod buffer;
mod engine_leave;
mod engine_request;
mod far_grep;
mod media;
mod takeover;
mod win_split;
pub use browser::{BrowserCall, BrowserScroll};
pub use buffer::{BufFormat, BufferHandle, FileFormat, HunkMark, LegendFit, TextEdit};
pub use engine_leave::{EngineLeave, Reattached};
pub use engine_request::{EngineRequest, RegisterType, ReplyToken, ReplyValue};
pub use far_grep::FarGrepFailure;
pub use media::{LoanOutcome, MediaCall, MediaCommand, TerminalLoan};
pub use takeover::TakeoverStep;
pub use win_split::WinSplit;

/// Every input `update()` can react to.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub enum Msg {
    /// Already-encoded nvim notation from the terminal input reader.
    Key(Key),
    /// One compacted damage batch, drained by the loop.
    Redraw(Vec<UiEvent>),
    /// Pump token: damage staged; the loop MUST drain it into `Redraw`
    /// before `update()` sees it (raw = silent no-op).
    RedrawReady,
    /// Reader token: engine stream ended; the loop resolves `ExitInfo` and,
    /// with it, whether this stop is a death to recover from or the
    /// session's own ending
    /// ([`SupervisionState::note_engine_leave`](crate::native::supervision::SupervisionState::note_engine_leave)).
    /// A death reaches `update()` as this same message and is acted on by
    /// the liveness fold a later pass takes; an exit is resolved into
    /// [`EngineDown`](Self::EngineDown) before `update()` sees anything.
    /// Carries the reader thread's own reason when it stopped reading for
    /// a cause other than the engine process simply exiting (e.g. an
    /// engine-initiated request it could not route because the runtime
    /// channel was gone), or `None` for an ordinary stream-ended exit. The
    /// reader thread never writes this to stderr itself: it runs headless
    /// behind the terminal's raw-mode alternate screen, so a direct write
    /// there would be invisible until an unrelated redraw scrolled past it
    /// or corrupt the screen outright. The caller stashes it (see the
    /// module doc's call site) and reports it only once the terminal is
    /// restored.
    EngineStopped {
        /// Which connection's reader announced this. One loop channel serves
        /// every engine a session opens, and the reader of an engine being
        /// replaced posts its stop after the replacement is already live, so
        /// a stop is only ever about the connection that carried it. The
        /// loop drops any whose generation is not the one it is running (see
        /// the module doc's call site).
        generation: u64,
        /// The reader thread's own reason, when it stopped reading for a
        /// cause other than the engine process simply exiting.
        reason: Option<String>,
    },
    /// Loop plumbing: startup's pre-attach key-buffering loop consumes this
    /// the moment the background attach thread has the engine up and its
    /// startup hooks registered, unblocking its `recv()` without a poll or
    /// a timer. Never reachable once the steady-state loop in
    /// `runtime::run` begins (the sender side only ever fires once, before
    /// that loop starts), but `update()` still carries a no-op arm for it,
    /// mirroring `RedrawReady`/`EngineStopped`'s contract.
    EngineReady,
    /// The startup ran out of time waiting for nvim's `VimEnter`, so the
    /// attach happens now with whatever the child is doing.
    ///
    /// A startup can stop short of `VimEnter` for as long as it likes --
    /// `vim.fn.input()` in a config, a `-- More --` prompt, a plugin
    /// manager installing on first launch -- and every one of those is a
    /// session nvim's own TUI would be showing something for. The attach
    /// is what makes them visible and answerable, so it cannot be left
    /// waiting on an event that may never come.
    AttachDeadline,
    /// A connection is attached, its pump is running, and view may ask it
    /// things: the moment the cutover hands the session over to a new engine,
    /// whether that is the first one or a replacement.
    ///
    /// Distinct from [`Msg::EngineReady`], which fires on the attach call
    /// returning and is consumed before the loop exists. This is folded, so
    /// the effects it owes are dispatched like any other.
    ///
    /// Carries no generation tag, and needs none: one place constructs it,
    /// synchronously, and hands it straight to the dispatcher on the same
    /// thread. It never crosses the message channel, so the race every
    /// engine-originated reply is tagged against -- a replacement engine
    /// writing into the sink its predecessor was given -- cannot reach it.
    EngineAttached,
    EngineDown(ExitInfo),
    /// The operating system asked this process to stop: `SIGHUP`, `SIGTERM`
    /// or `SIGINT` delivered from outside, carrying the signal number.
    ///
    /// Folded into an ordinary quit rather than handled where it arrives so
    /// the one teardown every other exit takes -- restore the terminal, stop
    /// the children, persist the theme -- covers the exits view did not
    /// choose too. A signal that ends the process where it lands leaves the
    /// terminal raw and on the alternate screen, which is the state a user
    /// has to repair from another shell.
    ///
    /// Not the raw-mode `<C-c>` a user types: raw mode clears `ISIG`, so
    /// that arrives as a key and never as a signal.
    Terminated {
        signal: i32,
    },
    EngineRequest(EngineRequest),
    Resized {
        width: u16,
        height: u16,
    },
    /// The capabilities after the terminal answered a capability question
    /// once the startup probe had already handed the tty over: a reply that
    /// arrived late (an ssh hop, a multiplexer, a busy host) and was
    /// recognized on the input path instead. They are what the same answer
    /// given in time resolves to, so a "no" to something the environment
    /// claimed lowers them as well.
    ///
    /// The frame on screen was painted at the capabilities this one
    /// supersedes, so the fold repaints. The terminal-side half of the
    /// change -- the keyboard-protocol push, the shadow's forced full
    /// repaint -- is the frontend's, and follows `Model::caps` on that
    /// repaint rather than needing a seam of its own.
    CapsAnsweredLate(crate::model::TermCaps),
    /// The terminal an [`Effect::LendTerminal`] lent is back, and how the
    /// loan ended. The frame on screen is whatever the borrower left, so
    /// the fold repaints.
    TerminalReturned(LoanOutcome),
    /// What tmux said about every terminal attached to its server, `None`
    /// when the read failed (see [`crate::model::TmuxGraphics::clients`]).
    TmuxClients(Option<crate::model::TmuxClients>),
    /// The most frames a second the terminal now takes a live picture at,
    /// `None` where it takes them at any rate the medium allows. Sent when
    /// the rate changes, and the playing video and the page are told it.
    LiveRate(Option<u32>),
    /// The terminal said view's window gained focus: a tmux window switched
    /// back to, or the terminal's own window raised.
    FocusGained,
    /// The terminal said view's window lost focus.
    FocusLost,
    /// How long the terminal reader may wait for the rest of a key code
    /// before reading what it has as the Escape key and the literal bytes
    /// behind it: nvim's own effective `ttimeoutlen`, relayed by the
    /// bridge. Zero is a real answer and the one both of nvim's sentinels
    /// resolve to -- `ttimeout` off, and a negative `ttimeoutlen` -- which
    /// is why there is no "never" to carry.
    ///
    /// The value belongs to the reader rather than to the model, so the
    /// loop hands it straight to the input source; the fold below is what
    /// a platform whose reader cannot take one does with it, which is
    /// nothing.
    EscapeTimeout(Duration),
    /// A terminal bracketed-paste payload.
    Paste(String),
    /// An input a DVR branch replays: folded as the input it wraps, logged
    /// already, and reaching no agent.
    Replayed(Box<Msg>),
    /// A terminal mouse event in nvim's button/action/modifier vocabulary.
    Mouse(MouseInput),
    /// The async reply to an `nvim_get_hl(0, {name = "Normal"})` probe
    /// issued by `Effect::Rpc(RpcCall::GetDefaultHl)` on every
    /// `DefaultColorsSet` (see that effect's doc comment for why the probe
    /// exists). `generation` must match `HlTable::probe_generation` at the
    /// moment `update()` applies this or it is dropped as stale -- a reply
    /// for a superseded `DefaultColorsSet` (a colorscheme change that landed
    /// while an earlier probe was still in flight) must never clobber a
    /// newer one. `fg`/`bg` are `None` exactly when the probe reply's wire
    /// map had no `fg`/`bg` key at all, i.e. genuinely unset -- decoded by
    /// `view-engine`, never re-derived from the wire-ambiguous
    /// `default_colors_set` values already in `HlTable::default_fg`/
    /// `default_bg`.
    HlProbeReply {
        generation: u64,
        fg: Option<u32>,
        bg: Option<u32>,
    },
    /// The reply to [`RpcCall::GetAccentHl`]: each group's foreground, or
    /// `None` where the colorscheme sets none.
    AccentProbeReply {
        generation: u64,
        function_fg: Option<u32>,
        statement_fg: Option<u32>,
        levels: crate::hl::LevelColors,
        syntax: crate::hl::SyntaxColors,
    },
    /// The async acknowledgement of one read-side liveness probe. Carries
    /// no value: that the engine answered at all is the whole signal, and
    /// `generation` names which probe it answered, so a reply arriving out
    /// of order can be folded in without moving the liveness verdict
    /// backwards -- the same stale-reply guard [`Msg::HlProbeReply`]
    /// documents, applied to a watch rather than to a colour.
    ///
    /// Recorded by the runtime loop's own liveness watch as it dispatches
    /// this, not by `update()`: the verdict is a reading of a connection,
    /// which this crate holds no state about.
    HeartbeatReply {
        generation: u64,
    },
    /// nvim has run [`RpcCall::ClaimStdoutTty`], so a key written from now
    /// on runs with the claim in force. Tagged with the connection's
    /// generation, like [`Msg::MappingsClaimed`], so an answer from a
    /// replaced engine releases nothing the replacement holds.
    StdoutTtyClaimed {
        generation: u64,
    },
    /// The runtime loop's folded reading of both sides of the engine
    /// connection, and how long that reading has held.
    ///
    /// `wedge` is `None` for a healthy connection, which is also how a wedge
    /// is retracted: the banner and the modal both come down on the first
    /// observation that no longer sees one. Carried as a message rather than
    /// applied by the loop directly so that the escalation rule -- banner
    /// now, modal after [`ENGINE_BUSY_MODAL_THRESHOLD`] -- lives in
    /// `update()` with every other state transition, and is provable with no
    /// engine attached.
    ///
    /// `observed_for` is measured by the loop, which owns the clock this
    /// crate does not have. It is the age of the current wedge, restarting
    /// whenever the verdict changes, and is `Duration::ZERO` on the
    /// observation that clears one.
    ///
    /// [`ENGINE_BUSY_MODAL_THRESHOLD`]: crate::native::supervision::ENGINE_BUSY_MODAL_THRESHOLD
    EngineLiveness {
        wedge: Option<crate::native::supervision::WedgeKind>,
        observed_for: Duration,
    },
    /// The session DVR's file work answered.
    DvrIo(crate::native::dvr::DvrIoReply),
    /// nvim answered [`RpcCall::FlushReplay`] `generation`, so it has run
    /// every input sent ahead of that request and every callback that
    /// input scheduled.
    ReplayFlushed {
        generation: u64,
    },
    /// nvim started the callback of [`RpcCall::FlushReplay`] `generation`,
    /// every input sent ahead of it having run.
    ReplayRan {
        generation: u64,
    },
    /// nvim started running the settle ([`RpcCall::FlushReplay`])
    /// `generation`, its startup having run.
    SettleStarted {
        generation: u64,
    },
    /// The startup of the engine asked for settle ([`RpcCall::FlushReplay`])
    /// `generation` stopped at a prompt, of the `kind` named: `input`,
    /// `confirm`, `hit-enter`, `more` or `getchar`. Said once per settle.
    StartupPrompt {
        generation: u64,
        kind: String,
    },
    /// The engine answered a settle ([`RpcCall::FlushReplay`]) `after` it
    /// started running, `capped` when its wait on a language server
    /// reached the cap, with the `kind` of prompt its startup stopped at
    /// first ([`Msg::StartupPrompt`]), if any.
    EngineSettled {
        after: Duration,
        capped: bool,
        prompted: Option<String>,
    },
    /// Whether nvim was blocked on a prompt when asked about the flush
    /// `generation` ([`RpcCall::ReplayBlocking`]).
    ReplayBlocking {
        generation: u64,
        blocking: bool,
    },
    /// Bound `generation` on an answer to [`RpcCall::FlushReplay`] elapsed
    /// ([`Effect::ScheduleReplayBound`]). A newer bound ends nothing here.
    ReplayUnanswered {
        generation: u64,
    },
    /// A user reached a native feature, either through one of view's
    /// registered default keys or through the `:View` command. `feature` is
    /// a [`registry`](crate::native::registry) id and `verb` the entry point
    /// named by the [`MappingSpec`] that registered the key.
    ///
    /// Unvalidated on arrival: the pair crosses back from nvim, where a user
    /// can type any words after `:View`, so the arm that handles this is
    /// what decides an unknown pair is not actionable.
    FeatureInvoke {
        /// The connection whose reader routed this, as
        /// [`Msg::EngineStopped`] carries one, or `None` for an invocation
        /// view raised itself. The loop orders a connection's redraw around
        /// that connection's own invocations, and one routed by an engine
        /// being replaced can still be queued once the replacement is live.
        generation: Option<u64>,
        feature: String,
        verb: String,
    },
    /// A `:` command line nvim has finished running, `line` the first
    /// [`LINE_REPORT_CHARS`](crate::native::submit_hold::LINE_REPORT_CHARS)
    /// characters of its text as submitted. nvim sends it on the channel
    /// `:View` notifies on once the line has returned to its main loop,
    /// after every invocation the line made, and for a line that failed,
    /// ran nothing or was refused. A line left with `<Esc>`, and a
    /// mapping's `<Cmd>`, send none.
    CommandLineRan {
        line: String,
    },
    /// nvim's answer to one [`RpcCall::RestoreLineReport`] that found the
    /// line report cleared, or no line left waiting to report: none of the
    /// first `armed` lines a command hold armed is reported after it.
    LineReportRestored {
        armed: u64,
    },
    /// How many views share this connection's server, sent to each of them
    /// whenever one joins or leaves it.
    ViewsAttached {
        count: u64,
    },
    /// The async answer to one [`RpcCall::ProbeSwapRecovery`]: what this
    /// connection's engine replayed out of a swap file while it was
    /// starting, whether it wrote its own report about doing so, and the
    /// error it raised if the recovery could not be performed at all.
    ///
    /// `recovered` is the full path of every buffer that came back holding
    /// work the file on disk does not have, each one a user is owed a line
    /// about. `swap_off` says the engine had `'swapfile'` off, which is why a
    /// restart's unsaved buffer can come back from disk alone, and `entered`
    /// marks the reading taken after `VimEnter`, the final one. `reported` is
    /// the wider one: nvim writes its multi-line recovery report whenever it
    /// replays a swap, so a recovery that restored nothing changed still
    /// leaves a report over the buffer that only a redraw takes down.
    /// `failure` is the third case and the one neither of the others can
    /// express: the recovery was asked for and did not happen, leaving an
    /// error on screen saying why. `empty` says whether that left the user
    /// looking at an empty buffer, and it is read out of the buffer rather
    /// than assumed from the error, because a failed recovery is not one
    /// shape -- some leave the file on disk in place.
    ///
    /// All of them are empty for the ordinary session, which is the common
    /// case and not an error: a session that met no swap file has nothing to
    /// announce and nothing on its screen to clear. The arm that folds this
    /// is what decides that, so the reading still arrives.
    ///
    /// `generation` must match the model's own outstanding swap probe, the
    /// same stale-reply guard [`Msg::HlProbeReply`] documents: a restart
    /// hands the replacement engine the sink the dead one wrote into.
    SwapRecovered {
        generation: u64,
        recovered: Vec<String>,
        reported: bool,
        failure: Option<String>,
        empty: bool,
        swap_off: bool,
        entered: bool,
    },
    /// The complete answer to one [`RpcCall::RegisterMappings`]: every
    /// default key the session registered, and whether it landed over a
    /// mapping the user's config had already made.
    ///
    /// One message rather than one per key. "What did view claim?" is a
    /// single fact the user is told once, and reassembling it view-side from
    /// N replies interleaved with startup traffic would make the report a
    /// function of arrival order.
    MappingsClaimed {
        claimed: Vec<MappingClaim>,
        /// Whether the user's config maps `:` in normal or visual mode,
        /// read off the same keymap snapshot the claims are built from.
        ///
        /// A field on this report rather than a question of its own: the
        /// chunk already has every keymap in hand before it sets the first
        /// key, and the palette's speculation
        /// ([`crate::native::speculate::may_speculate_cmdline`]) needs the
        /// answer per keystroke, which is not a thing to ask the engine for.
        colon_mapped: bool,
        /// The generation of the connection that answered, on the terms
        /// [`Msg::EngineStopped`] carries one: a reply the replaced engine's
        /// reader routed just before teardown must not count against the
        /// replacement's registrations.
        generation: u64,
    },
    /// The same reading taken again after a plugin loaded late, sent only
    /// when it disagrees with the last one.
    ///
    /// Separate from [`Msg::MappingsClaimed`] because it carries no claims:
    /// registration happens once, and a re-read that arrived as a claim
    /// report would replace the session's claim list with an empty one.
    ColonMappingRead {
        mapped: bool,
    },
    /// The key sequences the user's own config maps in normal mode, read
    /// by the mapping registration before it sets view's own keys, and how
    /// long nvim waits for the rest of one.
    ///
    /// A surface of view's own with a window of its own passes these keys
    /// on to nvim, the way a buffer tile does.
    UserMappingsRead {
        /// Each sequence as `keytrans()` spells it, the leader resolved.
        keys: Vec<String>,
        /// `'timeoutlen'`, or `None` where `'timeout'` is off.
        timeoutlen: Option<Duration>,
        /// The command-line mappings and abbreviations, which the input
        /// hold reads a submitted line through.
        cmdline: Vec<crate::native::submit_hold::CmdlineMap>,
    },
    /// Whose each of the user's own normal-mode mappings is, for the key
    /// log: each sequence as `keytrans()` spells it beside its owner, read
    /// with [`Msg::UserMappingsRead`] and sent again when an owner moves.
    UserMappingOwners {
        owners: Vec<(String, crate::native::mappings::MappingOwner)>,
    },
    /// nvim's own `:messages` as it stood at `VimEnter`, read once by the
    /// takeover ([`RpcCall::Takeover`]).
    ///
    /// Everything the child said before view had a UI to draw it on: a
    /// `vim.notify` a plugin raised while it was setting itself up, a lua
    /// error in the user's config, a swap notice. The child starts
    /// `--headless` and view attaches after `VimEnter`, so none of it
    /// crosses as `ext_messages` traffic and its stderr goes nowhere --
    /// without this it exists only inside nvim's own `:messages`, while
    /// view's notice tells the user the startup messages are in the
    /// history.
    ///
    /// One string, nvim's own rendering, split into lines by the model:
    /// what a `msg_show` would have carried per message is not recoverable
    /// after the fact, and the text a user reads back is the text nvim
    /// would have shown them.
    StartupMessages {
        text: String,
    },
    /// Whether a notifier other than nvim's own stands at `vim.notify`,
    /// read by the takeover ([`RpcCall::Takeover`]) after every step has
    /// run -- so it reports the sink the hand-back actually left, not the
    /// one the session started with -- and re-read at every idle
    /// transition by the message area's own channel reading, which is what sees a notifier a
    /// config installs on `UIEnter`, after the takeover has answered.
    ///
    /// What it decides: whether view's own notices are spoken through that
    /// sink ([`RpcCall::Notify`]) or painted as toasts. A plugin notifier
    /// draws a float, and a toast beside it would be a second notifier on
    /// screen; nvim's own default is an echo, which cannot render a
    /// multi-line notice at `cmdheight = 0` without a blocking hit-enter
    /// prompt, so a session with no plugin notifier keeps painting.
    ///
    /// `false` until the takeover answers, which is the painting side: a
    /// notice raised before the reply is one view can still show.
    NotifySinkRead {
        foreign: bool,
    },
    /// nvim applied a new colorscheme: the `ColorScheme` autocmd registered
    /// by [`RpcCall::RegisterBridge`] fired, carrying the scheme's name (or
    /// an empty string when nvim reported none).
    ///
    /// Carries no colors. The colors themselves arrive as ordinary
    /// `default_colors_set`/`hl_attr_define`/`hl_group_set` redraw events
    /// and are already in [`HlTable`](crate::hl::HlTable) by the time the
    /// next frame derives a
    /// [`Theme`](crate::theme::Theme) from it. What this message adds is
    /// the *fact* that a switch happened, which the redraw stream does not
    /// state anywhere: a highlight batch looks identical whether a plugin
    /// redefined one group or the user changed their whole colorscheme, so
    /// a consumer that must act once per switch (persisting the cold-start
    /// theme cache) has nothing else to hang off.
    ///
    /// # Ordering: neither this message nor its colors is guaranteed first
    ///
    /// nvim fires the autocmd while applying the scheme and flushes the UI
    /// batch afterwards, but that write order is not the order a consumer
    /// observes. Redraw damage reaches the runtime loop coalesced behind a
    /// wakeup token travelling the same channel, so highlights folded into a
    /// token that was already queued are delivered ahead of an announcement
    /// still waiting its turn. Both orders occur in ordinary sessions.
    ///
    /// A consumer that must act on the switch's colors therefore cannot read
    /// the highlight table on receipt and stop: reading here may see the OLD
    /// theme, and waiting for the next batch may wait forever because the
    /// new one already went by. Act on both edges instead -- on this message
    /// and on the following highlight-bearing batch -- and deduplicate on
    /// the state already acted upon.
    ColorSchemeChanged {
        name: String,
    },
    /// The colorscheme [`RpcCall::Colorscheme`] named is one nvim could not
    /// find, reported by the chunk that tried to apply it rather than
    /// inferred from a [`Self::ColorSchemeChanged`] that never arrived.
    ///
    /// A negative asked for as a positive: waiting for the announcement not
    /// to come needs a deadline, and every deadline short enough to be
    /// useful is one a plugin manager's own startup can outlast. The chunk
    /// already knows, because it is the caller of the command that failed.
    ColorSchemeMissing {
        name: String,
    },
    /// The `DiagnosticChanged` autocmd registered by [`RpcCall::RegisterBridge`]
    /// fired; `errors`/`warnings` are `vim.diagnostic.count(0)`'s totals for
    /// severities 1 and 2, computed inside the Lua callback itself (a
    /// synchronous, non-blocking nvim API call -- see
    /// `docs/statusline-wire-capture.md`'s "no worker crate" conclusion) so
    /// no separate RPC round trip is needed to learn the count that fired
    /// the autocmd in the first place.
    DiagnosticsChanged {
        errors: u32,
        warnings: u32,
    },
    /// The bridge's git-branch trigger group (`BufEnter`, `DirChanged`,
    /// `FocusGained`) fired and the Lua callback's `vim.system()` git lookup
    /// (async, off nvim's main loop) resolved. Empty `branch` means either
    /// no repo or the lookup failed -- the statusline segment hides itself
    /// on empty, the same convention `SegmentUpdate`'s other segments use.
    GitBranchChanged {
        branch: String,
    },
    /// The bridge's new `buffer` trigger group (`BufEnter`, `BufFilePost`,
    /// `BufWritePost`, `BufModifiedSet`) fired, carrying the current
    /// buffer's tail name and modified flag for the statusline's file
    /// segment. Deliberately not `TextChanged`/`TextChangedI`: those fire
    /// once per keystroke in insert mode, and `BufModifiedSet` alone already
    /// covers every actual modified-flag transition.
    BufferChanged {
        name: String,
        modified: bool,
        /// `vim.bo.filetype`, empty for a buffer nvim has detected none
        /// for. The bar's own filetype segment, which hides on empty the
        /// way every other segment does.
        filetype: String,
    },
    /// The bridge's `window` trigger group (`WinEnter`, `BufEnter`,
    /// `BufModifiedSet`, `DiagnosticChanged`, `VimEnter`) fired for one
    /// window, carrying everything that window's own status segments read.
    ///
    /// One window per message: the tiles each draw their own bottom edge.
    /// The trigger is throttled in Lua to one message per window per
    /// event-loop tick. A cursor motion sends none of these: the position
    /// they carry is kept current by `win_viewport` between reports.
    WindowStatus {
        win: crate::events::WinHandle,
        status: crate::model::WindowStatus,
    },
    /// The bridge's `buffers` trigger group (`BufAdd`, `BufDelete`,
    /// `BufEnter`, `BufModifiedSet`, `BufFilePost`, `OptionSet buflisted`
    /// and `VimEnter`) fired, carrying the whole listed-buffer set. The set
    /// replaces what `Model.buffers` held: nvim answers with the list, so
    /// a diff here would be a second reading of the same fact.
    ///
    /// Distinct from [`Msg::PickerBuffers`], which is the picker's own
    /// RPC reply and carries names alone.
    BufferList {
        buffers: Vec<crate::model::BufferEntry>,
    },
    /// The bridge relayed nvim's own `showtabline`: its reading at
    /// registration, and every `OptionSet showtabline` after it.
    ///
    /// Under `panes = "nvim"` this decides whether view reserves the top
    /// row at all, so a change to it resizes the engine's grid the same
    /// way a second tabpage opening does.
    ShowTablineChanged {
        value: u8,
    },
    /// nvim reported the tiled windows of its current tabpage: on a resize
    /// it made there, or as the answer to a request of view's that changes
    /// a window's size. Where each zoom the `window zoom` verb made stands,
    /// and which placements answer a size view asked for, are read from it.
    LayoutReported(crate::native::placement::LayoutReport),
    /// The bridge's float watcher saw a floating window, or saw one it had
    /// already reported move: geometry, anchor and whatever identity the
    /// window carries, in the grid's own cells.
    ///
    /// Not an event -- there is no event to have. Every plugin observed in
    /// `docs/surface-float-wire-capture.md` opens its float with
    /// `noautocmd = true`, so `WinNew` fires for none of them, and a
    /// completion menu is closed from inside a non-nested autocmd, so
    /// `WinClosed` does not fire for it either. What the bridge does
    /// instead is scan the window list, throttled, on the ordinary activity
    /// that brackets a float appearing (see `REGISTER_BRIDGE_CHUNK`); the
    /// throttle is what bounds this message's rate under a float storm.
    ///
    /// Repeats are ordinary and expected: a completion menu reuses one
    /// window id and re-sets its config as the candidate list narrows,
    /// which the watcher reports as a fresh sighting because it cannot know
    /// whether the move crossed onto a surface view owns.
    /// `update::surface_conflict` is what makes the repeat free.
    FloatObserved(crate::native::surfaces::FloatSighting),
    /// The end of one float scan: every [`Msg::FloatObserved`] since the
    /// last one of these is the complete set of floats nvim had open.
    ///
    /// The only way a closed float is observable. A window that goes away
    /// notifies nothing, and a scan that finds no floats sends nothing, so
    /// without a marker the wire cannot distinguish "the menu closed" from
    /// "no scan has run since". With one, a holder missing from a
    /// completed walk is a holder whose float is gone, which is what
    /// retires the notice about it (`update::surface_conflict`).
    FloatSweep,
    /// The decoded answer to one [`RpcCall::ReadFloatRows`]: the lines a
    /// withheld float was drawing.
    ///
    /// Correlated on `win` rather than tagged with a generation. The window
    /// handle is the correlation the withholding is already keyed on, and
    /// it is stable for exactly as long as that is (the capture measures
    /// one id reused across a cmdline session and never across two); a
    /// reply that outlives its own claim names a window nothing holds and
    /// is dropped where it arrives.
    FloatRows {
        /// The window the rows came off.
        win: u64,
        /// Its buffer's lines, top to bottom, as the holder rendered them.
        lines: Vec<String>,
    },
    /// One channel of a surface view owns was found holding something other
    /// than the value view keeps it at, and has been set back.
    ///
    /// Raised by the window-local hold ([`RpcCall::HoldWindowOption`]) at
    /// the session's own window events, so a window opened after the
    /// takeover is answered for as it opens rather than at the next redraw.
    /// The payload is the option's own name and the value found in it.
    /// The value goes to the message history, where a user can recognise
    /// what was drawing there; the notice names the channel alone.
    ChannelHeld {
        /// The nvim option, exactly as nvim spells it.
        channel: String,
        /// The value found in it: an option string, or the expression a
        /// config left there.
        holder: String,
    },
    /// The startup hold's deadline elapsed
    /// ([`Effect::ScheduleStartupHold`]) with no probe answer. Releases the
    /// hold, which is what makes an engine that never answers degrade to
    /// the behaviour view had before the hold existed rather than to
    /// silence.
    ///
    /// `generation` is the arming effect's own, echoed back: the timer
    /// thread a dead engine's attach armed still wakes, and a replacement
    /// that re-armed the hold on its own attach ignores an expiry that does
    /// not carry its generation
    /// (`SurfaceConflicts::engine_generation`), or the dead engine's clock
    /// would release the replacement's hold early.
    StartupHoldExpired {
        generation: u64,
    },
    /// The bound on a restart's held layout elapsed
    /// ([`Effect::ScheduleLayoutHold`]). Hands the screen to the
    /// replacement's own layout when `generation` is still the engine's.
    LayoutHoldExpired {
        generation: u64,
    },
    /// The bound on paint held while a tile's window settles elapsed
    /// ([`Effect::ScheduleTileSettle`]). Paints again when `generation` is
    /// still the hold's.
    TileSettleExpired {
        generation: u64,
    },
    /// The bound on held input elapsed ([`Effect::ScheduleChordHold`]): input
    /// that could begin a key not yet registered, and everything typed
    /// behind it. Arms the bound again while the
    /// takeover is unanswered and the ceiling has not passed; otherwise
    /// releases the held input whether or not nvim has run the
    /// registration yet, so an engine that cannot run it until a key
    /// arrives (a hit-enter prompt) still gets the key.
    ///
    /// `generation` is the arming effect's own, echoed back: a hold armed
    /// for a replaced engine must not release the hold its replacement
    /// armed.
    ChordHoldExpired {
        generation: u64,
    },
    /// The tree's selection rested on a picture for as long as
    /// [`Effect::ScheduleTreeHover`] asked. Previews it when `generation` is
    /// still the selection's rest.
    TreeHoverDue {
        generation: u64,
    },
    /// The bound on input held behind a submitted `:View` elapsed
    /// ([`Effect::ScheduleSubmitHold`]) with no word from the command, so
    /// the input goes wherever focus stands.
    ///
    /// `generation` is the arming effect's own: a hold that already ended
    /// and was armed again ignores the first one's clock.
    SubmitHoldExpired {
        generation: u64,
    },
    /// The slowest recent round trip has passed since a `:View` line nvim
    /// had not shown open went out ([`Effect::ScheduleSubmitSettle`]), so
    /// the last batch nvim sent answers every key up to its `<CR>`.
    /// `generation` is the hold's own, as for [`Msg::SubmitHoldExpired`].
    SubmitHoldSettle {
        generation: u64,
    },
    /// nvim answered an open [`RpcCall::OpenPicked`] asked for, so the
    /// input held behind it goes to the file it opened. `generation` is
    /// the call's own, echoed back.
    PickedOpened {
        generation: u64,
        /// The window nvim's cursor is in once the open has run, opened or
        /// refused; `None` where the answer carried no handle.
        window: Option<crate::events::WinHandle>,
    },
    /// nvim's `'timeoutlen'` elapsed on the keys a surface of view's own
    /// holds while they spell the start of a mapped sequence
    /// ([`Effect::ScheduleSequenceExpiry`]), so they go where nvim would
    /// send them: the whole mapping they spell, or the surface.
    ///
    /// `generation` is the arming effect's own: a key held since re-arms
    /// the bound, and the earlier clock ends nothing.
    SequenceExpired {
        generation: u64,
    },
    /// The complaint grace elapsed
    /// ([`Effect::ScheduleComplaintGrace`]). After this a complaint a named
    /// holder raises over the message area is left standing like any
    /// other window the session is holding.
    ///
    /// `generation` is gated on the same terms as
    /// [`Msg::StartupHoldExpired`]: a grace the dead engine's probe reply
    /// armed must not close the one the replacement's reply armed.
    ComplaintGraceExpired {
        generation: u64,
    },
    /// One `nvim_buf_lines_event` notification forwarded from a buffer
    /// attached via `RpcCall::BufAttach`. Carries nvim's own change shape
    /// verbatim -- distinct from [`Msg::BufferChanged`] (the statusline's
    /// narrower file-tail + modified-flag signal above, which has no
    /// line-range field to carry this and was never built to). The
    /// hunk-rebase state machine is its only consumer.
    ///
    /// `firstline`/`lastline` are 0-indexed and half-open, and name the OLD
    /// range being replaced -- not a range sized to match `linedata`'s
    /// length (a pure insertion has `firstline == lastline`, an empty old
    /// range at the insertion point; see
    /// `docs/nvim-buf-attach-wire-capture.md` capture #3). `linedata` is
    /// the new content for that range, empty for a pure deletion.
    /// `changedtick` is nvim's own edit counter, carried through unchanged.
    ///
    /// `generation` is `RpcCall::BufAttach`'s own generation, echoed back on
    /// every event this buffer's subscription produces -- see that call's
    /// own doc for why this is layered atop, not a substitute for, the
    /// wire's own unambiguous `buf` field.
    ///
    /// Bounded to the edited range by construction, on both ends: nvim never
    /// sends more than the changed lines (capture #1's `send_buffer: false`),
    /// and this type carries them through without ever re-deriving or
    /// widening the range -- so folding this into whatever state the
    /// hunk-rebase machine keeps costs work proportional to the edit, never
    /// to the buffer, the same key-dispatch-path latency contract every other
    /// per-keystroke message here keeps.
    ///
    /// `desynced` is `true` when this connection knows its own delivery
    /// cannot be trusted: either a prior event for this same `buf` was
    /// dropped at the send site (the reader thread's sink is a bounded,
    /// non-blocking `try_send` -- a burst of hunks from one logical edit
    /// can exceed its capacity; live capture
    /// (`docs/nvim-buf-attach-wire-capture.md` #8) shows a single `:%s`
    /// across 200 lines produces exactly ONE event, but undoing it (`u`)
    /// produces 200 single-line events, tick-coherent -- undo, not `:s`
    /// itself, is the realistic burst case), or a prior wire event for this
    /// `buf` failed to decode
    /// (a shape this crate did not expect, including `lastline == -1`). Both
    /// are marked on `buf`'s connection-side state and consumed by --
    /// stamped onto -- the next event this same `buf` manages to deliver, so
    /// the gap can never pass silently as an ordinary hunk: nothing recomputes
    /// a dropped or malformed event from "the next one" the way an ordinary
    /// per-keystroke miss might, because a `nvim_buf_lines_event` is a diff
    /// against a specific prior state, not a full re-readable snapshot.
    /// `desynced: true` obligates the consumer (the hunk-rebase state
    /// machine) to a full resync of `buf` rather than folding this hunk in
    /// atop state it can no longer trust.
    BufTextChanged {
        buf: BufferHandle,
        generation: u64,
        firstline: u64,
        lastline: u64,
        linedata: Vec<String>,
        changedtick: u64,
        desynced: bool,
    },
    /// `buf`'s `nvim_buf_attach` subscription ended on nvim's own initiative
    /// -- a `:edit!` reload, `:bwipeout`, or any other path `:help
    /// api-buffer-updates` documents firing `nvim_buf_detach_event` for --
    /// never emitted for a detach this connection itself asked for via
    /// `RpcCall::BufDetach`: that caller already knows synchronously, and
    /// `EngineHandle::note_buf_detach` clears the connection-side state
    /// before nvim's own confirmation ever arrives (see that method's own
    /// doc), so by the time the confirmation does arrive there is nothing
    /// left to report here. Without this, the hunk-rebase state machine has
    /// no way to learn its subscription died for a reason nobody on this
    /// side chose -- it would keep believing `buf` is live and never
    /// receive another `Msg::BufTextChanged` for it again.
    BufDetached {
        buf: BufferHandle,
        generation: u64,
    },
    /// The decoded answer to one `RpcCall::LoadHidden`: the real buffer
    /// handle nvim holds `path` under (creating an unlisted, hidden one when
    /// none exists yet), or `None` when the engine could not produce one.
    ///
    /// `generation` is the diff review's own, and must match the review's
    /// current one or the reply is dropped as stale -- the same discipline
    /// `Msg::PickerResults` documents, and for the same reason: a second
    /// proposal arriving while the first was still resolving must not bind
    /// its buffer onto the review that superseded it.
    ///
    /// `None` is not a protocol error but a real outcome: a path nvim
    /// refuses to load (a directory, an unreadable file) has no handle to
    /// give, and a review that silently believed it had one would offer an
    /// accept with nowhere to write.
    HiddenBufferLoaded {
        generation: u64,
        buf: Option<BufferHandle>,
        /// Whether this call is the one that created the buffer, as opposed
        /// to finding one `load_hidden` (or a real window) had already put
        /// there. Diagnostic only -- see [`RpcCall::LoadHidden`]'s own doc
        /// for why this never decides who may release the hold it came
        /// with.
        created: bool,
        /// The resolved buffer's `b:changedtick` at the moment it was
        /// resolved, so the first write can name a tick without waiting
        /// for an edit event to learn one. `0` when `buf` is `None`.
        changedtick: u64,
        /// The buffer's own text for each row span [`RpcCall::LoadHidden`]
        /// asked for, in the order it asked, read in the same call that
        /// resolved the buffer. Empty when it asked for none or `buf` is
        /// `None`.
        rows: Vec<Vec<String>>,
        /// How nvim writes the buffer's rows to its file, read in the same
        /// call, so text an agent took from the file's bytes can be
        /// compared with the rows.
        format: BufFormat,
    },
    /// nvim refused an `RpcCall::BufSetText` because the buffer's
    /// `b:changedtick` had moved past the one the call named: the text the
    /// edits were computed against is not the text in the buffer, so
    /// nothing was written.
    ///
    /// Not an error the user has to act on and not an engine failure --
    /// the ordinary outcome of typing in the buffer while a proposal was
    /// being accepted. The review that issued the write puts the hunks it
    /// had marked accepted back to stale, and the edit event that caused
    /// the tick to move re-anchors them a moment later.
    BufWriteRefused {
        buf: BufferHandle,
        generation: u64,
    },
    /// nvim applied an `RpcCall::BufSetText`, and the buffer's
    /// `b:changedtick` is now `changedtick`.
    ///
    /// The write's own confirmation, carried back rather than inferred from
    /// the edit event that follows it: that event arrives on the reader
    /// thread and is folded whenever the loop gets to it, so a second
    /// accept issued in the meantime would name a tick the buffer had
    /// already moved past and be refused for no reason. This is what makes
    /// two accepts in a row deterministic instead of a race with the
    /// editor's own event traffic.
    BufWriteApplied {
        buf: BufferHandle,
        generation: u64,
        changedtick: u64,
    },
    /// An `RpcCall::BufSetText` that may or may not have run: its answer
    /// did not arrive in time, or nvim raised an error part way through.
    /// The review reads the buffer again before it writes anything more.
    BufWriteUnconfirmed {
        buf: BufferHandle,
        generation: u64,
    },
    /// The decoded answer to one `RpcCall::AiFsRead`: the text nvim holds
    /// for the buffer that call named, or why it could not be read.
    ///
    /// `request_id` echoes the call's own, which carries the generation of
    /// the resolve the request rode: two agents can use the same request
    /// id, and the generation is unique across the process. Never
    /// superseded the way a picker reply is, unlike every picker and tree
    /// reply beside it: an agent's request is not replaced by a later one
    /// the way a keystroke replaces a query, so there is no stale answer to
    /// drop -- every one of these is owed an answer back to the agent that
    /// asked, and dropping one leaves the agent waiting forever.
    AiFsReadReply {
        request_id: u64,
        result: Result<String, crate::native::ai_event::FsError>,
    },
    /// The decoded answer to one `RpcCall::AiFsWrite`: the buffer's
    /// `b:changedtick` once the file was saved, or why the save did not
    /// happen. Correlated on `request_id` on the same terms as
    /// [`Msg::AiFsReadReply`].
    AiFsWriteReply {
        request_id: u64,
        result: Result<u64, crate::native::ai_event::FsError>,
        /// Whether the buffer's text was replaced, which a save that then
        /// failed leaves in place.
        applied: bool,
    },
    /// A `Route::Transient` toast's idle timeout elapsed with no other input
    /// to have dismissed it another way. `id` names the exact
    /// [`MessageEntry`](crate::model::MessageEntry) `toast::route` scheduled
    /// this for, since by the time the timer fires `Messages::push` may have
    /// appended or replaced other entries at arbitrary positions in the log.
    /// A no-op if that entry is already gone (cleared, replaced, or
    /// dismissed by a keypress in the meantime) -- expiry always races
    /// those, and losing the race is exactly "already handled", not an
    /// error.
    ToastExpired {
        id: MessageId,
    },
    /// One frame of the toast stack's dismissal motion elapsed. Advances
    /// [`ToastMotion::elapsed_steps`](crate::native::toast::ToastMotion) and
    /// nothing else: the model is already in its final state, so a tick that
    /// arrives with no motion live changes nothing and schedules nothing.
    AnimTick,
    /// The wakeup that would have carried the next [`Msg::AnimTick`] was
    /// never armed -- the OS refused the thread, or the loop's timer
    /// channel is unwired -- so nothing else will ever advance or retire
    /// the motion. Settles the stack on the frame it is already in, which
    /// is what a terminal below the full tier paints anyway.
    AnimDropped,
    /// The matcher worker's answer to one `Effect::PickerQuery`, streamed:
    /// the worker sends this as many times as its nucleo tick loop produces
    /// a new ranked prefix for a still-running Files scan, not once at the
    /// end. `generation` must match `PickerState::generation` at the moment
    /// `update()` applies this or it is dropped as stale, the same contract
    /// [`Msg::HlProbeReply`] documents for `HlTable::probe_generation` -- a
    /// reply for a query a keystroke has since superseded must never
    /// clobber a newer one.
    PickerResults {
        generation: u64,
        items: Vec<PickerItem>,
    },
    /// The matcher failed on the query `generation` names and dropped its
    /// matching state, so no results will follow for it. Generation-gated
    /// on the same terms as `PickerResults`.
    PickerFailed {
        generation: u64,
    },
    /// The decoded answer to one `RpcCall::ListBuffers`, resolving
    /// `Source::Buffers`'s corpus; see
    /// `docs/picker-buffer-list-wire-capture.md`. `buffers` is each listed
    /// buffer's handle and path, an empty path standing for nvim's own
    /// `[No Name]` scratch buffer. Generation-gated on the same terms as
    /// `PickerResults`.
    PickerBuffers {
        generation: u64,
        buffers: Vec<(u64, String)>,
    },
    /// The far host's listing of `root` for a remote session's Files
    /// picker, tagged with the generation the session opened under: each
    /// file relative to `root`, the folder nvim resolved, with what a local
    /// Files walk leaves out (folders, hidden names) left out here too, and
    /// `truncated` set where the listing stopped at its cap or its bound,
    /// and `missing` where `root` does not exist on the far host.
    FarPickerFiles {
        generation: u64,
        root: String,
        items: Vec<PickerItem>,
        truncated: bool,
        missing: bool,
    },
    /// One batch of a far live-grep search's matched lines, tagged with
    /// the query generation it was asked under, relative to `root`, the
    /// folder nvim resolved. `failure` says why the search could not
    /// search, on the batch that ends it, boxed to keep every message
    /// small, and `done` is set on the search's last batch.
    FarGrepLines {
        generation: u64,
        root: String,
        items: Vec<PickerItem>,
        failure: Option<Box<FarGrepFailure>>,
        done: bool,
    },
    /// The window nvim opened for one of view's own surfaces, answering
    /// one `RpcCall::OpenNativeWindow`. Binding the handle to the surface
    /// is what makes the next `win_pos` for it place a native pane, so
    /// this reply is the only thing that turns an ordinary window into
    /// one view paints. Generation-gated: a handle for a surface that has
    /// been closed and reopened since the call is dropped.
    NativeWindowOpened {
        /// Echoed back from the call.
        generation: u64,
        /// The surface the window was opened for.
        surface: crate::native::geometry::NativeSurface,
        /// The window, as nvim addresses it.
        win: crate::events::WinHandle,
    },
    /// The window nvim's cursor stood in when it answered one
    /// `RpcCall::ConfirmWindowLeave`, or `None` for an answer view could
    /// not read. It tells a move out of a native window that happened from
    /// one that moved nothing, which nvim's redraw cannot: an unmoved
    /// cursor sends no `grid_cursor_goto`, or re-sends the one it had.
    WindowLeft {
        /// The window, as nvim addresses it.
        win: Option<crate::events::WinHandle>,
        /// The number the request this answers went out with.
        seq: u64,
        /// The connection that answered, or `None` from a driver with no
        /// connection of its own. An answer from a replaced connection
        /// names a window in an engine that is gone.
        generation: Option<u64>,
    },
    /// `RpcCall::OpenNativeWindow` came back an error, so no
    /// `NativeWindowOpened` will ever answer this `generation`. Without a
    /// message of its own for this arm, the surface's `pending_open` flag
    /// (set the moment the call was made) never clears, and a guard that
    /// reads it -- the palette's own `CmdlineShow` open, which must never
    /// issue a second `OpenNativeWindow` while the first is still in
    /// flight -- refuses every future open of that surface forever, the
    /// failed one and all after it. Generation-gated on the same terms as
    /// `NativeWindowOpened`.
    NativeWindowOpenFailed {
        /// Echoed back from the call.
        generation: u64,
        /// The surface whose open failed.
        surface: crate::native::geometry::NativeSurface,
    },
    /// nvim has run a close of one of view's own windows
    /// ([`RpcCall::CloseNativeWindow`]), whether it closed the window or
    /// left it standing.
    NativeWindowClosed {
        /// The window the close named.
        win: crate::events::WinHandle,
    },
    /// A window view opened for a surface of its own now holds something
    /// else: nvim put a buffer there (a plugin autocommand, a quickfix
    /// jump, `:edit` typed inside it), and the window is the person's from
    /// that moment. The bridge sends this once per window taken, from the
    /// same Lua that hands the window's look back and forgets the surface
    /// ever claimed it.
    ///
    /// Without it view kept painting the surface's rows over a window nvim
    /// had given to a file, and the person could not see what they were
    /// editing until the next toggle.
    NativeWindowTaken {
        /// The surface whose window was taken.
        surface: crate::native::geometry::NativeSurface,
        /// The window taken, as nvim addresses it. A report parked behind
        /// a full channel can arrive after the surface was closed and
        /// opened again, and names the window it no longer holds.
        win: crate::events::WinHandle,
    },
    /// nvim closed a window view opened for a surface of its own, by any
    /// close that runs `WinClosed`. The open registers a one-shot
    /// `WinClosed` autocommand on the window it made, which sends this
    /// after the open's answer, so a window closed before nvim ever drew
    /// it, which leaves no `win_pos` and no `win_close` on the wire, still
    /// ends the open that claimed it.
    NativeWindowGone {
        /// The window nvim closed.
        win: crate::events::WinHandle,
        /// The connection that sent it, or `None` from a driver with no
        /// connection of its own. A notice from a replaced connection
        /// names a window in an engine that is gone, whose handle the
        /// replacement may have given to a live window.
        generation: Option<u64>,
    },
    /// The decoded answer to one `RpcCall::PreviewBufferWindow`, resolving the
    /// preview pane's text for the picker's selected candidate; see
    /// `docs/picker-preview-wire-capture.md`. `path` echoes back the path
    /// the request was issued for (the selection may have moved on by the
    /// time this lands, and the applier needs to know which candidate this
    /// answers, not only which generation). `loaded` is `false` exactly
    /// when nvim has no buffer open for `path` -- `lines` is empty in that
    /// case, and the applier's next step is
    /// `Effect::PickerPreviewFallbackWindow`, never this reply's own empty
    /// `lines` misread as "an empty file".
    /// Generation-gated on the same terms as `PickerResults`.
    PickerPreviewReply {
        generation: u64,
        path: String,
        loaded: bool,
        lines: Vec<String>,
    },
    /// The disk-fallback read `Effect::PickerPreviewFallbackWindow`
    /// requested, for a candidate `PickerPreviewReply` reported
    /// `loaded: false` for. `lines` is `None` for a path that does not
    /// exist or could not be read -- the preview pane shows nothing rather
    /// than a misleading placeholder for either. Generation-gated on the
    /// same terms as `PickerResults`.
    PickerPreviewFile {
        generation: u64,
        lines: Option<Vec<String>>,
    },
    /// The answer to one `Effect::DecodeImage`, echoing its `generation`
    /// and `purpose`. `image` is the decoded picture, shared with the decode
    /// worker's cache, or the reason it could not be decoded in words a
    /// person reads. The executor drops most answers a newer request of the
    /// same purpose superseded, though one can still arrive, so the receiver
    /// compares `generation` against the latest it asked for that purpose.
    ImageDecoded {
        generation: u64,
        purpose: ImageUse,
        image: Result<std::sync::Arc<crate::model::DecodedImage>, String>,
    },
    /// The media tile's player reporting where run `generation` is.
    MediaStatus {
        generation: u64,
        status: crate::native::media_view::MediaStatus,
    },
    /// The picture run `generation` drew last.
    MediaFrame {
        generation: u64,
        frame: crate::model::LiveFrame,
    },
    /// Run `generation` is over, and how it ended.
    MediaEnded {
        generation: u64,
        outcome: LoanOutcome,
    },
    /// A frame the browser `generation` drew.
    BrowserFrame {
        generation: u64,
        frame: crate::model::LiveFrame,
    },
    /// The page the browser `generation` shows now: its address and title.
    BrowserPage {
        generation: u64,
        url: String,
        title: String,
    },
    /// The answer to the browser `generation`'s hint request `request`:
    /// the links, buttons and fields on screen, each with its rectangle in
    /// page pixels, or `None` when the page could not be looked at.
    BrowserHints {
        generation: u64,
        request: u64,
        hints: Option<Vec<crate::native::browser_view::HintTarget>>,
    },
    /// The browser `generation` clicked nothing for a chosen hint: its
    /// element is gone, has left the screen or is covered.
    BrowserHintGone {
        generation: u64,
    },
    /// The browser `generation` said whether it draws the page: `false`
    /// while it holds the page hidden and sends no frame.
    BrowserVisible {
        generation: u64,
        visible: bool,
    },
    /// The browser `generation` stopped or never started, with the line a
    /// person is shown saying why.
    BrowserEnded {
        generation: u64,
        reason: String,
    },
    /// The `ignore`-walked filesystem scan's answer for one
    /// `Effect::TreeScan`, tagged `generation`
    /// (`TreeState::generation` at the moment `update()` emitted the
    /// request). Generation-gated on the same terms as `PickerResults`:
    /// `TreeState::apply_scan` drops a reply for any generation but its
    /// own.
    TreeScanResult {
        generation: u64,
        entries: Vec<crate::native::tree::TreeEntry>,
    },
    /// A far host's listing of `root`, tagged `generation`: each path
    /// relative to `root` with whether it is a folder, every path git
    /// ignores left out inside a work tree, and `truncated` set where the
    /// listing stopped at its cap or its bound. `root` is absolute on the
    /// far host. A root that does not exist lists nothing and sets
    /// `missing`, which tells it apart from an empty folder.
    FarTreeListing {
        generation: u64,
        root: String,
        paths: Vec<(String, bool)>,
        truncated: bool,
        missing: bool,
    },
    /// [`Msg::FarTreeListing`]'s answer as the tree's entries, already in
    /// the order the tree lists them, built off the loop by the worker
    /// `Effect::FarTreeEntries` hands the listing to.
    FarTreeScanResult {
        generation: u64,
        root: String,
        entries: Vec<crate::native::tree::TreeEntry>,
        truncated: bool,
    },
    /// `git status --porcelain=v2`'s answer for one `Effect::TreeGitScan`,
    /// tagged `generation` (`TreeState::git_generation` at the moment
    /// `update()` emitted the request). An empty `status` is not an
    /// error -- it is what a clean tree, or a tree with `git` absent from
    /// `PATH`, both report, and `TreeState::apply_git` renders either
    /// undecorated. Generation-gated on the same terms as `PickerResults`.
    ///
    /// `timed_out` tells apart the two ways `status` can be empty: `false`
    /// covers the ordinary cases above, `true` means the subprocess itself
    /// was killed for outliving its own bounded wait (a wedged `git`, not a
    /// clean or git-less tree) -- `update()` surfaces that case as a notice
    /// rather than rendering it identically to "nothing to decorate".
    TreeGitResult {
        generation: u64,
        status: Vec<crate::native::tree::GitEntry>,
        timed_out: bool,
    },
    /// The decoded answer to one `RpcCall::RenameFile`, tagged `generation`
    /// (`TreeState::generation` at the moment `update()` emitted the
    /// rename, reused rather than a fresh generation since the reply's
    /// only job is triggering the rescan that follows a successful
    /// rename -- see `RpcCall::RenameFile`'s doc). `ok` is `false` when the
    /// destination already existed or the rename otherwise failed; either
    /// way the buffer this rename targeted, if any, is left exactly where
    /// it was, so a failed rename never orphans it.
    TreeRenameReply {
        generation: u64,
        ok: bool,
    },
    /// The decoded answer to one `RpcCall::TreeCreatePrompt`: the filename
    /// text nvim's blocked `vim.fn.input()` collected, or `None` when the
    /// user cancelled (`<Esc>`) or submitted an empty answer -- the two are
    /// indistinguishable at the wire (both return `""`, verified live), and
    /// conveniently both mean "nothing to create" here. `generation` is
    /// `TreeState::generation` at the moment `update()` issued the prompt;
    /// `update()` drops a reply whose generation no longer matches the
    /// tree's current one (the tree was closed and reopened, or rescanned,
    /// while the prompt was still open), unlike `TreeRenameReply`'s reused
    /// generation, which names the rename call itself rather than a tree
    /// state to compare against.
    TreeCreatePromptReply {
        generation: u64,
        name: Option<String>,
    },
    /// The decoded answer to one `RpcCall::TreeRenamePrompt`, on the same
    /// "`None` means cancelled or empty" terms as
    /// [`Msg::TreeCreatePromptReply`]. `old_path` echoes back the entry the
    /// prompt was opened for (the reply itself carries no path), so a
    /// generation match still names the right file to rename even though
    /// nothing else about the tree's selection can move while the prompt
    /// holds focus.
    TreeRenamePromptReply {
        generation: u64,
        old_path: String,
        name: Option<String>,
    },
    /// The decoded answer to one `RpcCall::TreeDeleteConfirm`. `path` echoes
    /// back the entry the prompt was opened for, on the same terms
    /// `TreeRenamePromptReply::old_path` does.
    TreeDeleteConfirmReply {
        generation: u64,
        path: String,
        outcome: DeleteConfirmOutcome,
    },
    /// `Effect::TreeCreateFile`'s answer: `ok` is `false` when the
    /// destination already existed or the create otherwise failed. Either
    /// way nothing on disk changed that was not already there -- see
    /// `Effect::TreeCreateFile`'s doc on why `create_new` rather than a
    /// truncating write.
    TreeCreateFileResult {
        generation: u64,
        ok: bool,
    },
    /// Symmetric to [`Msg::TreeCreateFileResult`], for
    /// `Effect::TreeDeleteFile`.
    TreeDeleteFileResult {
        generation: u64,
        ok: bool,
    },
    /// Everything the agent side reports, in the closed vocabulary of
    /// [`AiEvent`]. One arm rather than one per agent event, because the
    /// crate that speaks the agent protocol is the only thing that ever
    /// constructs these and it has no business naming the rest of this
    /// enum -- the same boundary [`Effect::Rpc`] draws in the other
    /// direction.
    Ai(AiEvent),
    /// [`Msg::Ai`] from one named agent session. An untagged [`Msg::Ai`]
    /// is the first session's.
    AiFrom {
        agent: AgentId,
        event: AiEvent,
    },
    /// The trust store's own answer to one [`Effect::AiTrustSet`], carried
    /// back by the bin's executor -- the only code with a `view-ai`
    /// dependency -- so `update()` can fold the durable fact into
    /// `Model::ai_trusted` without ever calling into the store itself.
    /// `trusted` is `false` both for a user who declined and for a
    /// persistence failure after an affirmative answer: the store write is
    /// what durably grants trust, so a write that failed must not leave the
    /// in-memory model believing it succeeded anyway (see
    /// [`Effect::AiTrustSet`]'s own doc). `verb` is echoed back from the
    /// effect that produced this, unread on `trusted: false`, and used on
    /// `trusted: true` to re-dispatch the `Msg::FeatureInvoke` the trust
    /// gate interrupted -- see `update/mod.rs`'s `Msg::AiTrustResolved` arm.
    AiTrustResolved {
        trusted: bool,
        verb: String,
    },
    /// The paths the command line named, opened in order before the first
    /// key is read.
    OpenPaths {
        paths: Vec<std::path::PathBuf>,
    },
    /// The picture or video nvim was asked to edit and handed over
    /// ([`RpcCall::RegisterOpenHandoff`]). A path view sorts as text is
    /// dropped, since an edit of it would be handed straight back.
    OpenHandedOver {
        /// The connection whose reader routed this, as
        /// [`Msg::FeatureInvoke`] carries one, or `None` until the reader
        /// routes it. The loop applies what nvim drew before the hand-off
        /// ahead of it and the window with the edited buffer after it, since
        /// paint is held from the hand-off.
        generation: Option<u64>,
        path: std::path::PathBuf,
    },
    /// nvim has put back the buffer of the window an edit it handed over
    /// ([`Msg::OpenHandedOver`]) was made in. The redraw that shows it
    /// follows.
    OpenSettled {
        /// The connection whose reader routed this, as
        /// [`Msg::FeatureInvoke`] carries one, or `None` until the reader
        /// routes it. The loop applies the redraw that shows the buffer back
        /// after this, since that redraw is what ends the hold on paint.
        generation: Option<u64>,
    },
    /// A pattern of another group's autocmd that the hand-off
    /// ([`RpcCall::RegisterOpenHandoff`]) cannot compile, and so leaves out
    /// of the plugins that keep a picture or a video in nvim. Sent once per
    /// event, pattern and group, for the log.
    OpenPatternSkipped {
        event: String,
        pattern: String,
        group: String,
    },
    /// An out-of-band write to `path`, observed by the trusted-session fs
    /// watcher (`view_ai::watch`) over the trusted project root -- a write
    /// view itself did not route through ACP or any `RpcCall`, most notably
    /// an agent's own shell tool (the "no client can prevent" case the spec
    /// names for out-of-band writes).
    ///
    /// Carries no content: the watcher never reads the file itself (nvim
    /// owns all buffer text, the same authority split every other agent
    /// filesystem path already keeps), so this is purely the trigger to
    /// drive nvim's own decision via `RpcCall::Checktime` -- see
    /// `docs/checktime-wire-capture.md`.
    ///
    /// A batch rather than a single path: every probe costs nvim's own
    /// single-threaded main loop one pass over every loaded buffer, so the
    /// watcher collects whatever a short window brings and hands them over
    /// together (see `view_ai::watch`'s own doc, and the capture doc's
    /// case 8 for the reply shape that answers a batch).
    ///
    /// The watcher is the only source: a confirming second look at one path
    /// arrives as [`Msg::ConfirmExternalRemoval`] instead, because the reply
    /// it drives is the only one allowed to announce a removal and a fold
    /// that could not tell the two apart could not tell their replies apart
    /// either.
    ExternalWritesDetected {
        paths: Vec<std::path::PathBuf>,
    },
    /// The grace period [`Effect::ReprobeExternalWrite`] asked for has
    /// elapsed: take the second look at `path` that decides whether the
    /// `CheckTimeOutcome::FileGone` answer behind it is worth telling the
    /// user about.
    ///
    /// Its own message rather than an [`Msg::ExternalWritesDetected`] of one
    /// path, even though both drive the same `RpcCall::Checktime`: only the
    /// reply this look provokes may confirm a removal, so the fold has to
    /// know, at the moment it mints the request id, that this is the probe
    /// whose answer counts. A confirmation the watcher's own detections
    /// could also satisfy is one that a detection arriving long after the
    /// episode ended can satisfy too -- and announcing on that first answer
    /// is the flash the confirmation exists to prevent.
    ConfirmExternalRemoval {
        path: std::path::PathBuf,
    },
    /// The watch over the trusted project root is not covering everything
    /// it is documented to cover: the platform's watch limit was reached
    /// part way through registering, the backend reported lost events, or
    /// it could not be started at all.
    ///
    /// Its own message rather than a silent `None`: after any of those the
    /// session keeps running with out-of-band detection partly or wholly
    /// off, while `docs/ai.md` tells the user it is on. `reason` is written
    /// for that user, not for a log.
    ///
    /// The shell raises it for one more shape with the same consequence: a
    /// confirming second look ([`Effect::ReprobeExternalWrite`]) it could
    /// not schedule at all. A removal whose confirmation never runs is a
    /// removal that is never announced, which is detection silently not
    /// covering what it is documented to cover.
    ExternalWatchDegraded {
        reason: String,
    },
    /// The clipboard worker could not reach a system clipboard at all for a
    /// copy it was handed -- no display on this host, which is what an SSH
    /// session without forwarding looks like.
    ///
    /// Raised for the copy, not for the session: the worker cannot know at
    /// startup whether a clipboard will ever be wanted, and a host that
    /// gains one mid-session (a display claimed after the editor started)
    /// would be slandered by a notice raised on a probe. Deduplication is
    /// the model's, through `record_native_notice_once`'s family, so the
    /// worker sends this for every unreachable write and the user is told
    /// once while the line still stands.
    ///
    /// The copy is not lost when this arrives: the shadow register and the
    /// OSC 52 escape both still carry it, which is what the notice's own
    /// wording tells the user.
    ClipboardUnavailable,
    /// A copy of this many bytes reached neither tmux nor the terminal:
    /// tmux took none, and the escape that would carry it is over
    /// [`OSC52_MAX_PAYLOAD_BYTES`]. Raised once per such copy.
    TerminalCopyLost(usize),
    /// A thread of view's other than the loop's own panicked and ended.
    /// `thread` is its name and `log` the file the panic was written to,
    /// `None` where no such file could be written. Raised as a notice, so a
    /// feature that stops answering says why.
    BackgroundTaskFailed {
        thread: String,
        log: Option<std::path::PathBuf>,
    },
    /// The thread reading the keyboard ended while the loop still listened.
    /// No key reaches view after it, so the session ends with the terminal
    /// handed back and the reason printed.
    InputLost,
    /// The timer thread could not be started, so what the loop relies on
    /// it for, a notice leaving on its own or a key sequence timing out,
    /// does not happen. Raised once, as a notice that stays up.
    TimerUnavailable,
    /// The AI agent this session needs is not on the machine yet, and the
    /// download and install that fetch it are starting. Raised only for the
    /// first-run case that actually waits -- a session starting from a
    /// complete cache pays nothing and says nothing -- because minutes of a
    /// panel holding a turn with no output is indistinguishable from a
    /// feature that does not work. `detail` is written for that user, not
    /// for a log, on the same terms [`Msg::ExternalWatchDegraded`]'s
    /// `reason` is.
    AiProvisioning {
        detail: String,
    },
    /// The decoded answer to one `RpcCall::Checktime`, correlated on
    /// `request_id`. One entry per path the call carried, in the order it
    /// carried them; each path echoes the call back, since the reply itself
    /// carries nothing identifying, on the same terms
    /// [`Msg::PickerPreviewReply`]'s own `path` field does.
    CheckTimeReply {
        request_id: u64,
        results: Vec<(std::path::PathBuf, CheckTimeOutcome)>,
    },
}

/// What nvim did about one path in a `RpcCall::Checktime`.
///
/// A closed vocabulary rather than the wire's own `found`/`fired`/`forced`/
/// `ok` flags, because the combinations that matter are exactly these six
/// and the ones that do not are unrepresentable here: in particular a
/// forced reload -- the user's own answer to a conflict prompt -- can never
/// decode to the same value a fresh conflict does, which is what would
/// otherwise re-raise the prompt the user just answered, forever. See
/// `docs/checktime-wire-capture.md`'s outcome table for the wire shape each
/// one decodes from.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckTimeOutcome {
    /// No loaded buffer names the path at all -- nothing to conflict with,
    /// no UI (capture doc case 1).
    NoBuffer,
    /// nvim handled it by itself and said so by not raising
    /// `FileChangedShell`: either its own silent reload of an unmodified
    /// buffer facing a real external change (cases 2/6), or a self-write
    /// no-op where its own last-written mtime already matches the file
    /// (cases 4/5). Neither needs UI, and neither is this crate's to tell
    /// apart -- nvim already decided by the time this reply exists.
    HandledSilently,
    /// A genuine external change against a buffer carrying local edits nvim
    /// therefore left untouched -- the one shape that raises the conflict
    /// prompt (case 3).
    Conflict,
    /// The forced `:edit!` behind the user's own "reload, discard local
    /// edits" answer completed (case 7). Nothing to show: the prompt that
    /// asked for it is already closed and the buffer already holds the
    /// file's content.
    Reloaded,
    /// The forced `:edit!` raised instead (case 7a). The user's answer was
    /// destructive, so a discard that did not happen is reported rather
    /// than left to look like one that did.
    ReloadFailed,
    /// The path is no longer a readable file -- deleted, dangling, or now
    /// holding a directory, a socket, a device, or a pipe -- so nothing was
    /// read and the buffer still holds what it held (case 7e). Answered by
    /// the watcher's own probe and by a forced reload alike: the question
    /// "can nvim read this as a file" is the same one either way, and
    /// asking it once is what keeps a pipe from wedging nvim's main loop on
    /// whichever call reaches it first.
    ///
    /// Distinct from [`Self::Reloaded`] because `:edit!` on a missing path
    /// *succeeds* in nvim -- it opens a new, empty file -- so folding this
    /// as a completed reload would silently empty a buffer the user still
    /// has unsaved edits in.
    ///
    /// `modified` is the buffer's own state, and it decides which notice
    /// the user is owed: only a modified buffer is holding edits that exist
    /// nowhere else. Owed once the answer is confirmed, never on the first
    /// one -- a path is legitimately unreadable for the moment between the
    /// two halves of a save that unlinks before it rewrites, so the fold
    /// asks again a grace period later (`Effect::ReprobeExternalWrite`)
    /// before it says anything.
    ///
    /// Everything this answer owes waits for that confirmation, not just
    /// the notice: an open conflict prompt for the same path keeps offering
    /// "reload and discard the local edits" until the second look comes
    /// back, so the question stays answerable for a grace plus one round
    /// trip after the path stopped being readable. Answering it in that
    /// window issues the forced reload, whose own `FileGone` reply is
    /// confirmed on exactly the same terms -- so a user who asks to reload a
    /// path that has stopped being readable also waits a grace plus one
    /// round trip to be told it could not happen.
    FileGone { modified: bool },
}

/// The three outcomes [`Msg::TreeDeleteConfirmReply`] can carry, closed by
/// construction so a caller cannot observe "confirmed" and "a loaded buffer
/// blocked this" at once: the engine-side chunk checks `bufloaded` before it
/// ever offers `vim.fn.confirm`, so those two states are mutually exclusive
/// on the wire itself, not just by convention here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteConfirmOutcome {
    /// The user answered "Yes" (`vim.fn.confirm`'s first choice): the
    /// delete may proceed.
    Confirmed,
    /// `<Esc>`, "No", or an error reply -- all degrade to the same "safe
    /// default over an ambiguous or lost reply" precedent every other async
    /// reply in this crate follows.
    Declined,
    /// `path` names a file with a loaded buffer still open on it: the
    /// engine refused to even offer the confirm prompt, since deleting a
    /// path nvim still owns a buffer for would silently orphan it.
    BufferOpen,
}

/// One decoded mouse event in nvim `nvim_input_mouse` vocabulary: `button`
/// is one of `"left"`/`"right"`/`"middle"`/`"wheel"`/`"move"`; `action` is
/// `"press"`/`"drag"`/`"release"` for ordinary buttons, `"up"`/`"down"`/
/// `"left"`/`"right"` for the wheel, and ignored for `"move"`; `modifier` is
/// a string of single-char modifier prefixes (`"C-"`, `"S-"`, `"M-"`, in
/// that order, matching `view_tui::keys::encode_key`'s convention).
/// `row`/`col` are the raw terminal cell position the input reader
/// observed, zero-based; `update()` is what maps them into a grid and a
/// position inside it, since only it has the chrome-reservation state and
/// the pane layout to do so.
#[derive(Debug, Clone)]
pub struct MouseInput {
    pub button: String,
    pub action: String,
    pub modifier: String,
    pub row: u16,
    pub col: u16,
}

/// A key event already encoded to nvim `nvim_input` notation.
#[derive(Debug, Clone)]
pub struct Key {
    pub notation: String,
}

impl Msg {
    /// The input a [`Msg::Replayed`] wraps, or this message itself.
    #[must_use]
    pub fn unmarked(&self) -> &Msg {
        match self {
            Self::Replayed(inner) => inner.unmarked(),
            msg => msg,
        }
    }
}

/// How the engine process exited.
///
/// Producers compute `code` before this reaches `update()`: unix signal
/// death is `code = Some(128 + signal)`. `update()` maps `code: None`
/// (status unreadable) to exit 1. `RedrawReady`/`EngineStopped` are loop
/// plumbing: the loop resolves them before `update()`; `update()` returns
/// no effects for them (totality).
#[derive(Debug, Clone, Copy)]
pub struct ExitInfo {
    pub code: Option<i32>,
    /// Whether `code` came from a signal death rather than a normal exit
    /// status. The process exit code the bin crate reports is computed from
    /// `code` alone, but this is what separates an engine that died from one
    /// that was told to stop: see
    /// [`SupervisionState::note_engine_leave`](crate::native::supervision::SupervisionState::note_engine_leave),
    /// which recovers only from the former.
    pub by_signal: bool,
}

/// The leader nvim uses when `g:mapleader` is unset or empty.
pub const DEFAULT_MAPLEADER: &str = "\\";

/// nvim's default `'timeoutlen'`, how long it waits for the rest of a
/// mapped key sequence.
pub const DEFAULT_TIMEOUTLEN: Duration = Duration::from_millis(1000);

/// The largest base64-encoded [`Effect::Osc52Copy`] payload the runtime
/// loop will write to the terminal. A yank has no upper bound of its own
/// (`"+yG` on a large file yanks the whole buffer), while OSC 52 is
/// synchronous on the loop thread and unbounded terminal emulators exist
/// that buffer the entire escape before acting on it -- so an oversized
/// copy is skipped rather than base64'd and written, trading a silent
/// remote-clipboard miss (the local system clipboard write from the
/// companion `ClipboardWrite` effect still succeeds) for a bounded worst
/// case on the paint thread. 100 KiB of encoded bytes is roughly 75 KiB of
/// yanked text, generous for the terminal-copy use case OSC 52 exists for
/// and small enough that the write stays well under a frame budget on any
/// terminal that does act on it synchronously.
pub const OSC52_MAX_PAYLOAD_BYTES: usize = 100 * 1024;

/// Everything `update()` can ask the loop's executor to carry out. The
/// executor never blocks; every effect crosses a channel or is fired and
/// forgotten.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub enum Effect {
    Rpc(RpcCall),
    Reply {
        token: ReplyToken,
        value: ReplyValue,
    },
    /// Hands a paste read to the clipboard worker off the loop thread; the
    /// worker, not this arm, owns answering `token` (see
    /// [`EngineRequest::ClipboardGet`]). Never a cached read (Option A,
    /// rejected): the system clipboard can change between a cache refresh
    /// and the paste that reads it, and a cache would then hand back text
    /// the user did not most recently copy -- a silent data-correctness
    /// bug. `register` is `'+'` or `'*'`, forwarded unchanged; both map to
    /// the one system clipboard arboard exposes; there is no cross-platform
    /// primary-selection equivalent to give `'*'` a distinct backend.
    ClipboardRead {
        token: ReplyToken,
        register: char,
    },
    /// Hands a yank write to the clipboard worker the same way
    /// `ClipboardRead` hands off a paste; the worker owns answering `token`
    /// (see [`EngineRequest::ClipboardSet`]). Companion to
    /// [`Osc52Copy`](Self::Osc52Copy), which `update()` emits alongside
    /// this on every copy: the local write and the terminal escape are two
    /// effects from one arm, not a branch on whether a local display is
    /// present, so `"+yy` behaves identically over SSH. `regtype` is
    /// forwarded from `EngineRequest::ClipboardSet` unchanged; see
    /// [`RegisterType`] for why the local write needs it.
    ///
    /// `token` is `None` for a copy view itself initiated -- the message
    /// history's own `y`, which copies the selected line -- because no nvim
    /// request is blocked on it: the worker performs the write and replies
    /// to nobody, rather than answering a msgid that names some unrelated
    /// live request. A `Some` token keeps the one-reply-per-token contract
    /// exactly as before.
    ClipboardWrite {
        token: Option<ReplyToken>,
        register: char,
        lines: Vec<String>,
        regtype: RegisterType,
    },
    /// Writes an OSC 52 clipboard-set escape sequence to the real terminal.
    /// Routed to `view-tui`, never issued by the clipboard worker itself:
    /// only `view-tui` touches the terminal, and the worker thread writing
    /// raw bytes to stdout could interleave with the paint loop's own
    /// buffered frame flush. Carries no `ReplyToken`: unlike
    /// `ClipboardRead`/`ClipboardWrite`, nothing on the wire is blocked on
    /// this, so a terminal that ignores or strips OSC 52 costs nothing
    /// beyond the escape sequence itself -- which is also why the runtime
    /// loop's own drain site treats both a transient stdout error and a
    /// payload over [`OSC52_MAX_PAYLOAD_BYTES`] as skip-and-log rather than
    /// a session-ending failure: this effect is fire-and-forget end to end,
    /// never just at the wire-reply layer. `regtype` is the same one
    /// `ClipboardWrite` carries for this copy: the remote clipboard this
    /// escape targets must see the identical linewise/charwise text shape
    /// the local system clipboard just got, not a charwise-only rendering
    /// of the same `lines` (see [`RegisterType`]).
    ///
    /// Inside tmux the runtime hands this copy, and a
    /// [`TermWrite`](Self::TermWrite), to its clipboard worker, which
    /// copies through tmux's own `load-buffer -w` and writes the escape
    /// only for a copy tmux did not take.
    Osc52Copy {
        register: char,
        lines: Vec<String>,
        regtype: RegisterType,
    },
    /// Writes bytes nvim formed itself straight to the real terminal, the
    /// passthrough half of [`Osc52Copy`](Self::Osc52Copy).
    ///
    /// nvim's own OSC 52 clipboard provider -- what a user's `g:clipboard`
    /// selects over SSH, and the case view's provider registration stands
    /// down for -- emits its escape through `nvim_ui_send`, already encoded.
    /// The escape still has to cross to the terminal from the one thread
    /// allowed to write there, so it rides the identical channel, cap and
    /// skip-and-log policy `Osc52Copy` does; the only difference is that the
    /// bytes arrive formed rather than being built at the drain.
    ///
    /// Carries whole escapes only, never a stream: `update()` forwards a
    /// `ui_send` payload only when it is a self-contained OSC 52 clipboard
    /// *write*, which is fire-and-forget and provokes no reply. Everything
    /// else a plugin may send through `nvim_ui_send` -- a DA1, an XTGETTCAP
    /// request, a cursor-shape query -- is a question, and the answer would
    /// land on view's stdin where the key reader would surface it as typed
    /// text, so it is dropped rather than written. The one question view
    /// does honour, the OSC 52 read query, is honoured without asking the
    /// terminal anything (see [`ClipboardQuery`](Self::ClipboardQuery)).
    TermWrite {
        bytes: Vec<u8>,
    },
    /// Hands the terminal to another program until it gives it back, which
    /// [`Msg::TerminalReturned`] reports.
    LendTerminal(TerminalLoan),
    /// Hands the media tile's player a call (see [`MediaCall`]).
    Media(MediaCall),
    /// Hands the browser tile's browser a call (see [`BrowserCall`]).
    Browser(BrowserCall),
    /// Mirrors into view's own clipboard state a copy nvim's OSC 52
    /// provider has already performed, the second half of the same
    /// `ui_send` payload [`TermWrite`](Self::TermWrite) carries out.
    ///
    /// Tokenless, for the same reason `TermWrite` is: nvim is not blocked
    /// on this, it did the copy itself. Without it the clipboard worker's
    /// shadow register stays empty for the whole session -- view's own
    /// provider stands down precisely when a user configures one, so
    /// [`ClipboardWrite`](Self::ClipboardWrite) never runs -- and the
    /// [`ClipboardQuery`](Self::ClipboardQuery) answering that user's next
    /// `"+p` would report nothing. Carries text rather than lines and a
    /// regtype because the escape it was decoded from carries neither: the
    /// trailing newline in the text is the whole linewise signal (see
    /// [`RegisterType`]), and it survives untouched.
    ClipboardStore {
        register: char,
        text: String,
    },
    /// Answers the OSC 52 read query nvim's own provider issues for a
    /// `"+p`, from view's clipboard rather than from the terminal.
    ///
    /// The provider sends `OSC 52 ; {selection} ; ?` through `nvim_ui_send`
    /// and then sits in `vim.wait` for a `TermResponse`. Forwarding the
    /// query to the real terminal is not an option -- view reads its stdin
    /// through a key decoder, so the terminal's answer would be typed into
    /// the buffer (see `update::ui_event`'s forwarding policy) -- but the
    /// answer does not have to come from the terminal: the clipboard worker
    /// already holds one, and `nvim_ui_term_event` is the documented way for
    /// an external UI to raise `TermResponse` itself.
    ///
    /// Tokenless: nvim is spinning in `vim.wait`, not blocked on an
    /// `rpcrequest`, so there is no msgid to answer. The obligation is
    /// stricter than a reply token's all the same, because it carries a
    /// deadline a token does not: the provider waits one second, and past
    /// that echoes a notice that raises a hit-enter prompt -- an editor
    /// wedged until a keystroke on any window under 100 columns -- before
    /// waiting nine seconds more. So a late answer costs exactly what
    /// silence costs, and the executor and the clipboard worker each bound
    /// their own path rather than assume the clipboard is quick (see the
    /// worker's `READ_BUDGET`). Nothing to report, and a read that
    /// overruns, both answer an empty payload, which the provider's own
    /// capture accepts and returns from at once.
    ClipboardQuery {
        register: char,
    },
    Quit {
        exit_code: i32,
    },
    /// Tears the current engine down and brings a fresh one up, keeping the
    /// session and its terminal.
    ///
    /// Carried by the loop rather than the executor: the executor holds only
    /// a clone of the engine's RPC handle, while the `Engine` value whose
    /// lifetime this effect changes belongs to the loop. Recovery is nvim's
    /// own -- the fresh engine inherits whatever its swap file persisted, and
    /// view replays nothing, since it never held authoritative buffer text
    /// to replay.
    RestartEngine,
    /// Arms the idle-expiry timer for one `Route::Transient` toast: after
    /// `after` elapses with no other effect having cancelled it, the timer
    /// worker sends `Msg::ToastExpired { id }` back into the loop, from the
    /// one timer thread every scheduled message shares. Chosen over
    /// evaluating expiry at paint time (shape B in the design note) because
    /// the runtime loop has no free-running clock: nothing else causes a
    /// repaint on an idle editor, so a paint-time check would never re-run
    /// and the toast would never expire.
    ScheduleToastExpiry {
        id: MessageId,
        after: Duration,
    },
    /// Wakes the loop for the next frame of a live toast motion, on
    /// [`Effect::ScheduleToastExpiry`]'s shape and served by the same
    /// timer thread.
    ///
    /// Returned only while a motion is actually live, which is the whole
    /// damage-driven property: an idle stack -- the overwhelmingly common
    /// case -- returns this never, so nothing puts a free-running timer on
    /// an editor sitting still. `an_idle_stack_schedules_no_tick` is what
    /// holds that, since a scheduler that always re-arms looks identical
    /// from every other angle.
    ///
    /// The one effect here whose loss has to be told back to `update()`:
    /// a motion nobody will tick is a stack frozen mid-slide, so a wakeup
    /// that could not be armed answers [`Msg::AnimDropped`] instead of
    /// going quiet.
    ScheduleAnimTick {
        after: Duration,
    },
    /// Arms the startup hold's deadline: after `after` elapses the timer
    /// worker sends [`Msg::StartupHoldExpired`] into the loop. Exactly
    /// [`Effect::ScheduleToastExpiry`]'s shape and served by the same
    /// timer thread, because it is the same thing -- a wakeup on a loop
    /// with no free-running clock.
    ///
    /// The degrade when a runtime or harness drops this effect is stated
    /// rather than hidden: the first keypress becomes the hold's only
    /// remaining release, so an engine that dies before the probe answers,
    /// in a session where nobody types, keeps its startup messages in the
    /// history and paints none of them.
    ///
    /// `generation` names the engine the deadline is armed for, and the
    /// expiry carries it back unchanged ([`Msg::StartupHoldExpired`]).
    ScheduleStartupHold {
        after: Duration,
        generation: u64,
    },
    /// Arms the bound on a restart's held layout: after `after` the timer
    /// worker sends [`Msg::LayoutHoldExpired`] carrying `generation`. The
    /// same timer thread as [`Effect::ScheduleStartupHold`]. Dropped, the
    /// layout is held until the replacement's own windows settle.
    ScheduleLayoutHold {
        after: Duration,
        generation: u64,
    },
    /// Arms the bound on paint held while a tile's window settles: after
    /// `after` the timer worker sends [`Msg::TileSettleExpired`] carrying
    /// `generation`. The same timer thread as
    /// [`Effect::ScheduleStartupHold`]. Dropped, paint waits for nvim's
    /// answer however long it takes.
    ScheduleTileSettle {
        after: Duration,
        generation: u64,
    },
    /// Arms the bound on input held because it could begin a key not yet
    /// registered: after `after`
    /// elapses the timer worker sends [`Msg::ChordHoldExpired`] into the
    /// loop. The same timer thread and the same shape as
    /// [`Effect::ScheduleStartupHold`].
    ///
    /// The degrade when a runtime or harness drops this effect: the hold
    /// ends only on nvim's reply to the registration, or on a message
    /// prompt nvim raises while it is held.
    ScheduleChordHold {
        after: Duration,
        generation: u64,
    },
    /// Arms the tree's picture preview: after `after` the timer worker sends
    /// [`Msg::TreeHoverDue`] carrying `generation`. The same timer thread
    /// as [`Effect::ScheduleChordHold`]. Dropped, the tree previews nothing.
    ScheduleTreeHover {
        after: Duration,
        generation: u64,
    },
    /// Arms the bound on input held behind a submitted `:View`: after
    /// `after` elapses the timer worker sends [`Msg::SubmitHoldExpired`]
    /// into the loop. The same timer thread as
    /// [`Effect::ScheduleStartupHold`].
    ///
    /// The degrade when a runtime or harness drops this effect: a `:View`
    /// that never reports back keeps its input held until the next one
    /// does.
    ScheduleSubmitHold {
        after: Duration,
        generation: u64,
    },
    /// Arms the wake on input held behind a `:View` line nvim had not shown
    /// open by its `<CR>`: after `after`, the slowest recent round trip,
    /// the timer worker sends [`Msg::SubmitHoldSettle`] into the loop. The
    /// same timer thread as [`Effect::ScheduleSubmitHold`].
    ///
    /// The degrade when a runtime or harness drops this effect: a `:` nvim
    /// read as text in one batch keeps the keys behind it held until the
    /// hold's bound.
    ScheduleSubmitSettle {
        after: Duration,
        generation: u64,
    },
    /// Arms the bound on keys a surface holds while they spell the start
    /// of a mapped sequence: after `after` elapses the timer worker sends
    /// [`Msg::SequenceExpired`] into the loop. The same timer thread as
    /// [`Effect::ScheduleSubmitHold`].
    ///
    /// The degrade when a runtime or harness drops this effect: the held
    /// keys wait for the next key typed on that surface.
    ScheduleSequenceExpiry {
        after: Duration,
        generation: u64,
    },
    /// Arms the bound on the answer to a branch replay's flush or settle:
    /// after `after` elapses the timer worker sends
    /// [`Msg::ReplayUnanswered`] into the loop. The same timer thread as
    /// [`Effect::ScheduleSequenceExpiry`].
    ///
    /// The degrade when a runtime or harness drops this effect: a flush
    /// nvim never answers keeps review and DVR commands, new agents and
    /// switching agents doing nothing until the engine restarts or the next
    /// branch.
    ScheduleReplayBound {
        after: Duration,
        generation: u64,
    },
    /// Arms the complaint grace's deadline: after `after` elapses
    /// the timer worker sends [`Msg::ComplaintGraceExpired`] into the loop.
    /// The same timer thread and the same shape as
    /// [`Effect::ScheduleStartupHold`], for the same reason -- `update()`
    /// has no clock.
    ///
    /// The degrade when a runtime or harness drops this effect is stated
    /// rather than hidden: the grace never closes, so a float a named
    /// holder draws over the message area is taken down for the rest of
    /// that engine's life whenever its rows read as a complaint about the
    /// surfaces view took.
    ///
    /// `generation` is carried and echoed on the same terms as
    /// [`Effect::ScheduleStartupHold`]'s.
    ScheduleComplaintGrace {
        after: Duration,
        generation: u64,
    },
    /// Adds every key in `keys` to the first-run record under this
    /// session's config in one write, so the next launch finds them told and
    /// records the same findings to the history alone. `update()` has no
    /// filesystem access; the `view` bin owns the record and its path.
    ///
    /// The degrade when a runtime or harness drops this effect: the next
    /// launch tells the user again.
    RecordAnnounced {
        keys: Vec<String>,
    },
    /// Re-nominates `path` after a grace period, so an answer of
    /// [`CheckTimeOutcome::FileGone`] is confirmed before anything is said
    /// about it. The executor sleeps and sends
    /// [`Msg::ConfirmExternalRemoval`] naming this one path, which drives
    /// the same `RpcCall::Checktime` a watcher's own batch does -- the point
    /// is a second stat taken later, and a reply the fold can recognise as
    /// the answer to this probe rather than to some other nomination of the
    /// same path.
    ///
    /// The grace itself belongs to the shell, not to this crate: it is
    /// keyed to the filesystem watch's own coalesce window
    /// (`view_ai::FILE_GONE_GRACE`), which `view-core` cannot see and must
    /// not restate. A save that unlinks its target before rewriting it is
    /// nominated while the path is genuinely absent, and announcing that
    /// first answer would flash "no longer a readable file on disk" over an
    /// ordinary save and then retract it.
    ///
    /// One timer per path per gone episode, never one per detection: the
    /// fold emits this only for a `FileGone` answer that is neither a
    /// confirmation nor a repeat of a notice already standing for the path,
    /// and a `FileGone` answer requires a loaded buffer for that path
    /// (`CHECKTIME_CHUNK` answers `found = false` above its own stat), so
    /// the count is bounded by open buffers rather than by whatever a build
    /// just deleted -- and a path that stays unreadable under a watch that
    /// keeps nominating it costs one timer per notice, not one per window.
    ReprobeExternalWrite {
        path: std::path::PathBuf,
    },
    /// Hands a picker query to the matcher worker off the loop thread; the
    /// worker, not this arm, owns streaming back `Msg::PickerResults`.
    /// Issued whenever a picker overlay opens (empty `needle`, seeding the
    /// worker's corpus for `source`) and on every query edit thereafter.
    /// `generation` is `PickerState::generation` at the moment `update()`
    /// emitted this, so a reply the worker is still computing when a later
    /// keystroke supersedes it can be told apart from a current one.
    ///
    /// `resolved` carries a corpus `view-native` cannot gather itself:
    /// `Source::Buffers`'s listed-buffer names, decoded from
    /// `Msg::PickerBuffers` (the RPC reply only `view-engine` can issue,
    /// per the crate boundary -- see `update::update`'s `PickerBuffers`
    /// arm). `Some` replaces the worker's cached corpus for `source` before
    /// matching; `None` reuses whatever corpus is already cached for it,
    /// which is every query after the first for `Source::Files` (the worker
    /// walks the tree itself, once, on the first query) and every query
    /// after the seeding one for `Source::Buffers`. `Source::LiveGrep` never
    /// takes this path: the query text is the search pattern itself, not a
    /// fuzzy filter over a static corpus, so the worker re-walks and
    /// re-searches on every distinct query rather than caching a corpus to
    /// filter.
    PickerQuery {
        generation: u64,
        needle: String,
        source: Source,
        resolved: Option<Vec<PickerItem>>,
    },
    /// Tells the matcher worker to drop its live `Session` (see
    /// `view_native::picker::matcher::Session`), the moment a picker overlay
    /// closes rather than only when a later, differently-sourced query
    /// happens to replace it. A `Files` scan is a background thread that
    /// keeps walking a possibly huge tree until told otherwise; without this
    /// effect, closing a picker (the dominant way a user abandons a scan --
    /// `<Esc>` on a topmost `Picker` overlay, see `update::update`'s
    /// `Msg::Key` arm) would leave that thread running unobserved, since
    /// `PickerQuery`'s own session-replacement path only fires on the next
    /// `MatchRequest` for a different source, which may never arrive.
    /// Carries no fields: the worker keeps at most one session alive at a
    /// time, so "close it" needs no source or generation to disambiguate.
    PickerClose,
    /// Reads `path` from disk off the paint loop, for a preview candidate
    /// `Msg::PickerPreviewReply` reported `loaded: false` for -- nvim has no
    /// buffer open for it, so there is no RPC content to read instead. The
    /// read itself is plain `std::fs` I/O in `view-native`
    /// (`view_native::picker::preview::read_window`), never RPC: only
    /// `view-engine` speaks RPC, and this path exists precisely because RPC
    /// already answered "nothing to read here." `generation` is
    /// `PickerState::generation` at the moment `update()` emitted this, the
    /// same contract every other picker generation carries. Only
    /// `line_count` lines of `path` from the 1-based `first_line` on are
    /// read, the window the `RpcCall::PreviewBufferWindow` it follows asked
    /// nvim for.
    PickerPreviewFallbackWindow {
        generation: u64,
        path: String,
        first_line: u64,
        line_count: u64,
    },
    /// Decodes the picture at `path` off the paint loop and answers
    /// `Msg::ImageDecoded` with the same `generation` and `purpose`. A newer
    /// request of the same purpose stops this one before its own decode
    /// starts, so one decode runs per purpose; a stopped decode's answer is
    /// usually dropped, and the receiver compares `generation` for the one
    /// that is not.
    DecodeImage {
        generation: u64,
        path: std::path::PathBuf,
        purpose: ImageUse,
    },
    /// Hands an `ignore`-walked filesystem scan of `root` to a worker off
    /// the loop thread; the worker, not this arm, owns streaming back
    /// `Msg::TreeScanResult`. Issued once when a tree overlay opens and
    /// again whenever `TreeState::request_rescan` allocates a fresh
    /// generation (today, only after a successful rename -- see
    /// `RpcCall::RenameFile`'s doc on why that reply cannot rely on the
    /// autocmd bridge's ordinary write callbacks to trigger it).
    TreeScan {
        generation: u64,
        root: std::path::PathBuf,
    },
    /// Hands a `git status --porcelain=v2` refresh of `root` to a worker off
    /// the loop thread; the worker, not this arm, owns answering
    /// `Msg::TreeGitResult`. Issued when a tree overlay opens and again on
    /// every autocmd bridge write/focus callback while it stays open --
    /// never on a timer, so a tree left open and idle issues no background
    /// git traffic at all.
    TreeGitScan {
        generation: u64,
        root: std::path::PathBuf,
    },
    /// Hands a far host's listing to a worker off the loop thread, which
    /// orders it into the tree's entries and answers
    /// `Msg::FarTreeScanResult` carrying `generation`, `root` and whether
    /// the listing or the ordering stopped short.
    FarTreeEntries {
        generation: u64,
        root: String,
        paths: Vec<(String, bool)>,
        truncated: bool,
    },
    /// Tells the tree's scan worker to cancel any filesystem walk still in
    /// flight, the moment the sidebar closes -- see `Effect::PickerClose`'s
    /// doc for the identical problem this solves on the other overlay:
    /// `tree::fs::scan` walks the whole tree in one blocking call with no
    /// generation check of its own until it returns, so a huge tree closed
    /// mid-scan would otherwise keep a thread walking it, unobserved, for as
    /// long as the walk takes. Carries no fields, like `PickerClose`: the
    /// executor keeps at most one tree scan's cancel flag alive at a time.
    TreeClose,
    /// Creates a new, empty file at `path` on disk, refusing to overwrite an
    /// existing one -- see the executor's own doc for why `create_new`
    /// rather than a plain truncating write. A genuine filesystem effect,
    /// never RPC: an as-yet-nonexistent path names no buffer for nvim to
    /// own, so there is nothing for the engine to be authoritative over
    /// until the file is opened afterward (an ordinary
    /// `RpcCall::OpenPicked`). `generation` is `TreeState::generation` at the
    /// moment `update()` emitted this, carried through to the reply
    /// (`Msg::TreeCreateFileResult`) on the same terms `RpcCall::RenameFile`
    /// carries it to `Msg::TreeRenameReply`: not compared against the
    /// tree's own counters on arrival, since the reply's only job is
    /// triggering the rescan that follows a successful create.
    TreeCreateFile {
        path: std::path::PathBuf,
        generation: u64,
    },
    /// Deletes the file at `path` from disk. A genuine filesystem effect
    /// like `TreeCreateFile`, and, symmetrically, never issued for a path
    /// with a loaded buffer still open on it: `update()` only ever emits
    /// this from a `DeleteConfirmOutcome::Confirmed` reply, and the engine
    /// side of that reply (`TREE_DELETE_CONFIRM_CHUNK`) already refused to
    /// offer the confirm prompt at all when `bufloaded` found one -- the
    /// same buffer-identity boundary `RpcCall::RenameFile` draws, enforced
    /// here rather than merely documented. `generation` carries through to
    /// `Msg::TreeDeleteFileResult` on the same terms `TreeCreateFile`'s
    /// does.
    TreeDeleteFile {
        path: std::path::PathBuf,
        generation: u64,
    },
    /// Persists the user's answer to the per-project AI trust gate
    /// (`update/invoke.rs`'s `feature_invoke`) through
    /// `view_ai::TrustStore::set_trusted`, the one crossing point plain data
    /// takes instead of a call: `view-core` cannot depend on `view-ai` (see
    /// `scripts/audit-deps.sh`), so the write itself happens in the bin's
    /// executor, which answers with [`Msg::AiTrustResolved`] once the write
    /// (or its failure) is known. Never issued for a prompt whose answer
    /// routes to the engine instead -- see `PromptState`'s own `Origin`
    /// distinction (`native/prompt.rs`). `verb` is the pending
    /// `Msg::FeatureInvoke` this gate interrupted, carried through
    /// unopened by the executor and handed straight back on
    /// [`Msg::AiTrustResolved`] so an affirmative answer can re-dispatch it.
    AiTrustSet {
        project_root: std::path::PathBuf,
        trusted: bool,
        verb: String,
    },
    /// Hands one [`AiCommand`] to the session of `agent` off the loop
    /// thread. Non-blocking like every other effect: the session queues the
    /// command onto its own channel and returns, so a busy or wedged agent
    /// can never stall the executor -- the same contract "the paint loop
    /// never awaits RPC" states for [`Rpc`](Self::Rpc), extended to agent
    /// traffic.
    AiTo {
        agent: AgentId,
        command: AiCommand,
    },
    /// A prompt the user submitted from the AI panel's composer for the
    /// session of `agent`, carrying only `text` -- never a pre-assembled
    /// [`AiCommand::Prompt`], and never this crate's own [`Effect::AiTo`].
    /// `view-core` is pure (no I/O, no RPC), so it cannot itself perform the
    /// four context reads
    /// (`current_buffer`, `selection`, `cursor`, `diagnostics`, `quickfix`)
    /// a submitted prompt is owed; nor can it depend on `view-ai` to turn
    /// their results into [`crate::native::ai_event::ContextBlock`]s (the
    /// dependency direction `scripts/audit-deps.sh` enforces runs the other
    /// way). The bin's executor is what can do both: it performs the reads
    /// off the loop thread (they are synchronous, bounded-timeout RPC
    /// requests, not the fire-and-forget notify every other `Rpc` effect
    /// here is -- issuing them on the loop thread would violate "the paint
    /// loop never awaits RPC"), assembles the context via
    /// `view_ai::context::assemble`, and only then hands the agent session
    /// the completed [`AiCommand::Prompt`]. A read that errors, or that had
    /// nothing to report, omits its block rather than blocking the prompt
    /// on it -- see `EngineReadSnapshot`'s own doc for why an absent field
    /// and a failed read are the same state.
    AiSubmitTo {
        agent: AgentId,
        text: String,
    },
    /// Stops the session of `agent` and its process, queued behind every
    /// command and prompt already handed to it. The loop never waits on the
    /// process: the stop is a signal, and the process is collected off the
    /// loop thread.
    AiEnd {
        agent: AgentId,
    },
}

/// The value side of [`RpcCall::HoldOption`] and its window-local twin,
/// spelled in Rust's own scalar types so `view-core` stays free of `rmpv`:
/// the crate that speaks the wire maps each variant onto a msgpack value.
///
/// Deliberately NOT `#[non_exhaustive]`, unlike its neighbours here. These
/// three are nvim's whole option value domain (`:help option-types`:
/// number, boolean, string), so the enum is closed by the API it models
/// rather than by this crate's current needs, and every mapping of it can
/// be total. A fourth variant would be a genuine change of what an nvim
/// option is, and the compile error it would cause at each mapping site is
/// the desired outcome: an unmapped option value silently degrading to a
/// no-op would leave a feature believing it had taken over a surface it
/// never touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OptionValue {
    /// A number option, e.g. `laststatus`.
    Int(i64),
    /// A boolean option, e.g. `ruler`.
    Bool(bool),
    /// A string option, e.g. `statusline`.
    Str(String),
}

/// Where a proposal's file is shown when no window already has it open.
///
/// Resolved from `[ai.review] open_target`, defaulting to
/// [`Self::Current`]: "show me this file" means the current window
/// everywhere else in view (the picker and the tree both do this), and a
/// review that rearranged the user's layout would be the one surface that
/// does not. [`Self::Split`] is there because review is the one case with
/// a real argument for the other answer -- you are being asked about
/// someone else's change to a file you may not have been reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewOpenTarget {
    /// Show the file in the window the user is in.
    #[default]
    Current,
    /// Split, leaving whatever the user was reading beside it.
    Split,
}

/// What a picture is decoded for. Each purpose supersedes only its own
/// earlier requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageUse {
    /// The picture viewer.
    Viewer,
    /// The picker's preview pane.
    PickerPreview,
    /// The file tree's hover preview.
    TreeHover,
}

/// The window a picker result opens in.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenIn {
    /// The window the picker was opened from.
    Current,
    /// A vertical split of it.
    Vertical,
    /// A horizontal split of it.
    Horizontal,
    /// A new tab.
    Tab,
}

/// Where [`RpcCall::MoveWindowToTabpage`] takes a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabpageDestination {
    /// Tabpage N, one-based in `tabpagenr('$')`'s own numbering. Past the
    /// last tabpage a new one opens at the end.
    Tabpage(u32),
    /// A new tabpage after the current one, where `<C-w>T` opens it.
    NewAfterCurrent,
    /// A new tabpage before tabpage N, where `<C-w>{N}T` opens it.
    NewBefore(u32),
}

/// A closed vocabulary of RPC calls instead of `(method, Vec<Value>)`: core
/// stays rmpv-free and an unencodable call is unrepresentable. Runner-up
/// (stringly method + opaque params) rejected: re-opens the door to core
/// building wire values.
// PartialEq/Eq (which `Msg` and `Effect` do not carry): a call is a value a
// caller assembles ahead of emitting it, so the assembled call has to be
// comparable to the exact call that was meant, field for field, without a
// hand-written `matches!` arm per variant that silently stops checking a
// field the day one is added.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpcCall {
    /// `:detach`: the engine closes this channel and keeps running.
    Detach,
    Input {
        notation: String,
    },
    TryResize {
        width: u16,
        height: u16,
    },
    /// `nvim_ui_try_resize_grid`: one window grid's inner size inside the
    /// layout slot nvim keeps for it. `0, 0` clears the request and gives
    /// the window its whole slot back.
    ///
    /// The request stands until it is replaced, so a slot that moves under
    /// a later split leaves a grid sized for the slot it used to have.
    TryResizeGrid {
        grid: GridId,
        width: u16,
        height: u16,
    },
    Paste {
        text: String,
    },
    /// `nvim_ui_set_option`, taking an `ext_*` surface from the engine or
    /// handing it back on a UI that is already attached.
    ///
    /// A look flip changes which surfaces view draws itself, and the
    /// session cannot be restarted to say so. Fire-and-forget: the answer
    /// is the redraw traffic that follows, and the connection orders this
    /// ahead of the resize issued behind it.
    SetUiExt {
        surface: crate::native::ext::Ext,
        on: bool,
    },
    /// The terminal said view's window gained or lost focus: nvim fires
    /// `FocusGained` or `FocusLost` and nothing else. A gain is followed by
    /// [`RpcCall::ChecktimeShown`], which is how a file changed elsewhere is
    /// found.
    ///
    /// Fire-and-forget: what the autocommands do arrives as redraw traffic.
    SetFocus {
        gained: bool,
    },
    /// `nvim_set_current_tabpage`, for a click on a pill tab.
    ///
    /// It selects by handle: the pill names a handle, while `:tabnext`
    /// takes an ordinal, and an ordinal read off a row drawn one frame ago
    /// selects the wrong tabpage the moment one closed in between.
    /// Fire-and-forget -- nvim's own `tabline_update` is what tells view the
    /// switch happened.
    SelectTab {
        tab: u64,
    },
    /// `nvim_set_current_buf`, for a click on a pill buffer, on the same
    /// terms as [`SelectTab`](Self::SelectTab).
    SelectBuffer {
        buf: u64,
    },
    /// Shows `lines`, the `:View doctor` report, in a read-only scratch
    /// buffer named `view://doctor` in a tab of its own, reusing the buffer
    /// and its window while either is open. Fire-and-forget on
    /// [`SelectTab`](Self::SelectTab)'s terms.
    ShowReport {
        lines: Vec<String>,
    },
    /// Forwards one mouse event via `nvim_input_mouse`.
    ///
    /// `row`/`col` are coordinates inside `grid`, which the mouse routing
    /// arm resolves from the pane the pointer visually hit. Under
    /// `ext_multigrid` the two are inseparable: the same `(row, col)` names
    /// a different cell in every window, and a screen coordinate sent with
    /// the wrong grid lands in the wrong buffer rather than nowhere.
    InputMouse {
        button: String,
        action: String,
        modifier: String,
        grid: GridId,
        row: u16,
        col: u16,
    },
    /// Sets one nvim option to `value`, keeps it there for the rest of the
    /// session, and reports the value it displaced, for a surface view has
    /// taken over from a renderer that is still running.
    ///
    /// A one-shot write is not enough for a takeover. A renderer that owns
    /// a surface re-asserts its own option on its own events -- a
    /// status-line config re-running its setup on `ColorScheme` and on
    /// `OptionSet background` sets `laststatus` back (observed live against
    /// the compat harness's heavy fixture: `laststatus` returned to `2` on
    /// the first `:colorscheme` after a plain set to `0`). Nothing about
    /// that fails loudly: view would go on drawing a status line it no
    /// longer owned, over the one nvim had resumed drawing.
    ///
    /// The report is what makes the takeover legible, on the same terms as
    /// its window-local twin: view says once per config what was drawing
    /// the surface, naming the surface and the channel, with the `[native]`
    /// line that gives the surface back, and records the value in the
    /// message history. The channels this one covers are
    /// read with it, since a renderer writes the option nvim evaluates
    /// rather than the one that leaves it a row.
    ///
    /// Reversible on exactly the same terms as every other call here: the
    /// hold is session state, never a config edit, so it is gone the moment
    /// the session ends and it is never issued for a feature the user has
    /// turned off. The one exception is the tiles leg of a look-keyed hold
    /// ([`ChannelValue::held_by_look`](crate::native::channels::ChannelValue::held_by_look)),
    /// which [`ReleaseOption`](Self::ReleaseOption) gives back when the
    /// look leaves tiles.
    HoldOption {
        name: String,
        value: OptionValue,
    },
    /// Takes down the hold [`HoldOption`](Self::HoldOption) installed on
    /// `name` and puts back the value the first hold of it found.
    ///
    /// A look flip away from tiles sends it for an option only the tiles
    /// look was holding, so the user's own value is in force again under
    /// `panes = "nvim"`. An option nothing holds is left as it is.
    ReleaseOption {
        name: String,
    },
    /// Sets one window-local nvim option to `value` in every window, keeps
    /// it there, and reports each window that was holding something else.
    ///
    /// The window-scoped form of [`HoldOption`](Self::HoldOption), and a
    /// separate call rather than a field on it because the two are
    /// different mechanisms. A global option has one value and one
    /// `OptionSet` to guard; a window-local one has a value per window and
    /// a new window every time a split, a tab or a plugin's own scratch
    /// buffer opens, so the hold has to run again for each of them.
    ///
    /// The report is what makes the takeover legible: the value found in a
    /// window is whatever wrote it -- an option string, or an expression
    /// calling into a plugin -- and view says so once, naming the surface,
    /// the option and that value, with the `[native]` line that gives the
    /// surface back.
    ///
    /// Runs on the session's own window events and never per key or per
    /// frame, so the cost is one option read per window per window-opening
    /// event.
    ///
    /// Reversible on exactly the same terms as every other call here:
    /// session state, never a config edit.
    HoldWindowOption {
        name: String,
        value: OptionValue,
    },
    /// Re-points `vim.notify` at the engine's own default and keeps it there
    /// for the rest of the session, so every message a plugin raises through
    /// it crosses as `ext_messages` traffic and is drawn as one of view's
    /// toasts rather than as a float composited over view's chrome.
    ///
    /// The takeover has to hold for the same reason [`HoldOption`](Self::HoldOption)
    /// does, and rather more urgently: a notifier's documented setup
    /// assigns the global directly, and a config can patch it again from a
    /// deferred load, which runs after `VimEnter` -- after the point a plan
    /// is applied. A one-shot assignment is overwritten in the ordinary
    /// case.
    ///
    /// Carries no payload: what the function is re-pointed *at* is the
    /// engine's own default behaviour, which `view-engine` reproduces from a
    /// live capture of it (`docs/vim-notify-takeover-wire-capture.md`)
    /// rather than from a value a caller could get wrong. Re-pointing at the
    /// function that was installed when the plan ran would take a plugin's
    /// own notify whenever the user's `init.lua` set it directly.
    ///
    /// Reversible on exactly the same terms as every other call here: the
    /// hold is session state, never a config edit, so it is gone the moment
    /// the session ends and it is never issued at all for a user who has
    /// turned `notifications` off.
    HoldNotify,
    /// Raises one of view's own notices through the session's own
    /// `vim.notify`, for a session that left the messages surface with nvim
    /// (`[native] notifications = false`).
    ///
    /// The inverse of [`HoldNotify`](Self::HoldNotify), and issued by the
    /// same sessions that never issue it: view's notices are the only
    /// traffic view still has to place, and a handed-back session places it
    /// where the user's own notifications go rather than in a toast stack
    /// painted over the notifier drawing them. What that sink is has
    /// already been settled by the session's own `vim.notify`, so this
    /// carries text and no opinion about the renderer.
    ///
    /// One severity for every notice, the engine's `INFO`, because view's
    /// own stack draws them all alike: a level chosen here would be a
    /// distinction the shipped surface does not make.
    ///
    /// Fire-and-forget like every other `RpcCall`. A notice that cannot be
    /// delivered because the engine is gone is one nobody could have read
    /// anyway, and the engine-down condition itself is never routed here --
    /// it stays a painted notice for exactly that reason
    /// (`Messages::paints`).
    Notify {
        text: String,
    },
    /// Attaches view as nvim's UI, externalizing exactly `surfaces`.
    ///
    /// Issued after nvim's own `VimEnter`, never at spawn: the child runs
    /// its startup `--headless` and the attach is what turns the settled
    /// screen into the first frame (see
    /// [`crate::model::Model::takes_attach`], which is the only place this
    /// is built).
    ///
    /// Fire-and-forget like every other `RpcCall`, and it can be: nvim
    /// answers an attach it accepts with the redraw batch itself, and an
    /// engine that cannot answer at all is already the engine-down path.
    UiAttach {
        width: u16,
        height: u16,
        surfaces: Vec<crate::native::ext::Ext>,
        /// Names `stdin_fd` in the attach options, for a session that
        /// handed the child a duplicate of its own stdin
        /// (`:help ui-startup-stdin`).
        stdin_relay: bool,
    },
    /// Issues an async `nvim_get_hl(0, {name = "Normal"})` probe, tagged
    /// with `generation` (`HlTable::probe_generation` at the moment
    /// `update()` emitted this, from its `DefaultColorsSet` arm). Resolves
    /// the wire ambiguity `default_colors_set` alone cannot: nvim sends
    /// `rgb_bg = 0` both when `Normal` has no background at all and when a
    /// colorscheme genuinely sets `guibg = #000000`, and a probe reply's
    /// `fg`/`bg` map key presence disambiguates the two. Fire-and-forget
    /// like every other `RpcCall`: the reply crosses back as
    /// `Msg::HlProbeReply` through the same dispatch seam other
    /// engine-originated traffic uses, never by blocking the caller that
    /// emitted this effect.
    GetDefaultHl {
        generation: u64,
    },
    /// `nvim_get_hl` for the two syntax groups the accent role resolves
    /// from and the four diagnostic groups a toast's frame takes its level
    /// colour from. A separate probe from
    /// [`GetDefaultHl`](Self::GetDefaultHl) because nvim broadcasts none of
    /// these groups: `hl_group_set` covers the UI elements only, so they
    /// can be read no other way.
    ///
    /// Carries the same `generation` the `Normal` probe beside it does, so
    /// a reply that crossed a colorscheme change is dropped by the same
    /// comparison.
    GetAccentHl {
        generation: u64,
    },
    /// Runs nvim's own `:colorscheme name`, the answer `[ui] theme` gives
    /// when it names one.
    ///
    /// The command, never a palette: view holds no colors of its own, so a
    /// named scheme is applied by the engine that owns the vocabulary and
    /// view's chrome is then derived from the highlight table nvim reports
    /// for it, exactly as it is for a scheme the user's own config chose.
    /// A second palette view maintained beside nvim's would be a set of
    /// colors nvim does not know about, which is the one thing the theme
    /// contract forbids.
    ///
    /// Issued off nvim's own `VimEnter` rather than at attach: the point of
    /// naming a scheme in `view.toml` is to end on it, and a scheme applied
    /// before the user's config sources is one that config then replaces.
    ///
    /// Fire-and-forget like every other `RpcCall`, with the one failure the
    /// caller cannot predict -- a name nvim cannot find -- crossing back as
    /// [`Msg::ColorSchemeMissing`] rather than blocking anyone.
    Colorscheme {
        name: String,
    },
    /// Hands a picture or a video nvim is asked to edit to view's own open,
    /// for each class `image` and `media` turn on. The window keeps the
    /// buffer it had and the opened path arrives as [`Msg::OpenHandedOver`].
    /// These are left to nvim: a path that is not a readable file, a name
    /// that is only an extension, a background load, and a file the
    /// config's own handlers or plugins claim. `OPEN_HANDOFF_CHUNK` in
    /// `view-engine` states the full rule.
    ///
    /// Issued off nvim's own `VimEnter`, so every engine a session starts
    /// carries it.
    RegisterOpenHandoff {
        image: bool,
        media: bool,
    },
    /// Reads what this engine recovered on the user's behalf while starting,
    /// and answers with the reading as [`Msg::SwapRecovered`], tagged with
    /// `generation`.
    ///
    /// Issued off nvim's own `VimEnter` rather than off the attach that
    /// preceded it: nvim opens the files it was given after config sourcing,
    /// so the reading is not final until `VimEnter` fires, and one taken at
    /// attach time races the recovery it is asking about.
    ///
    /// Fire-and-forget like every other `RpcCall`: the reading crosses back
    /// through the same dispatch seam other engine-originated traffic uses,
    /// never by blocking the caller that emitted this effect.
    ProbeSwapRecovery {
        generation: u64,
    },
    /// Asks nvim to clear and redraw its screen, which is also how it is
    /// told that the messages it has shown are over.
    ///
    /// The retraction is the point, not the repaint. With `ext_messages`
    /// attached nvim puts no message in the grid, so anything it reported --
    /// a swap-recovery report a user never asked for, most of all -- is
    /// view's own overlay until nvim retracts it with a `msg_clear`. Which
    /// ex command actually produces one is `view-engine`'s to know and its
    /// `redraw_live.rs` to pin; the two candidates do not behave alike.
    ///
    /// Not a substitute for damage-driven painting, and never issued per
    /// frame: a full repaint discards every reuse the grid's own damage
    /// tracking earns, so this belongs only where view knows the screen is
    /// showing something the user did not ask for.
    Redraw,
    /// Tells nvim this UI's stdout is a real terminal, which is what starts
    /// `ui_send` delivery and so [`Effect::TermWrite`].
    ///
    /// Emitted from the `VimEnter` arm rather than asked for at attach time:
    /// nvim's own `nvim.tty` defaults look for a `stdout_tty` UI while
    /// runtime files load, and a UI that already claimed one is queried and
    /// then waited on for 100 ms it will never answer -- eating the
    /// keystrokes pressed in that window. Claiming it once those defaults
    /// have looked and moved on costs nothing (see `view_engine`'s
    /// `STDOUT_TTY_OPTION`).
    ///
    /// What the late claim gives up: nvim drops an `ui_send` issued before
    /// any UI holds the option, so a yank or a paste that runs while startup
    /// is still going is lost: one a config performs, or a `<C-r>+` typed at
    /// a startup prompt. nvim runs a key as soon as it reads it and this
    /// call only later, from its main loop, so a key written behind the
    /// claim can still run first. Input from the `VimEnter` pass on is
    /// therefore held until [`Msg::StdoutTtyClaimed`] says the claim has
    /// run. A key that reaches nvim before the `VimEnter` pass is not held,
    /// since a startup prompt may be waiting on it. A key no prompt reads
    /// waits in typeahead until `VimEnter` returns. The startup hook view's
    /// engine installs holds that event for up to 200 ms, until this claim,
    /// written behind the attach, has run, so a paste among those keys keeps
    /// its query. Keys buffered while view attaches are replayed behind the
    /// pass and are held.
    ClaimStdoutTty,
    /// Every takeover call this session owes nvim, as one `nvim_exec_lua`
    /// request answering once.
    ///
    /// The calls in `steps` are each a chunk nvim can run on its own, and
    /// were each their own message until the cost of that showed up where
    /// it hurts: they are issued from inside the `view_vim_enter`
    /// rpcrequest handler, so every one of them is a message nvim services
    /// before it can produce the frame the user is waiting for, and the
    /// attach rides behind all of them. One request carries the same work
    /// with one parse, one dispatch and one reply.
    ///
    /// The reply is the takeover's own answer: the keys the mapping step
    /// claimed ([`Msg::MappingsClaimed`]) and what nvim said while it was
    /// starting ([`Msg::StartupMessages`]), which is the one moment view
    /// can read messages raised before it had a UI to draw them on.
    ///
    /// Not the whole takeover: `nvim_ui_attach` and `nvim_ui_set_option`
    /// are remote-only (absent from `vim.api` -- verified against the
    /// pinned engine), because both are about the UI on the *calling*
    /// channel, so they stay their own messages behind this one.
    Takeover {
        steps: Vec<TakeoverStep>,
    },
    /// Registers `specs` as real nvim mappings and the `:View` command, in
    /// one chunk, and answers with every claim as [`Msg::MappingsClaimed`].
    /// `channel_id` is view's own RPC channel: the registered right-hand
    /// side notifies back over it, so a key press reaches `update()` the
    /// same way any other engine-originated traffic does.
    ///
    /// Issued after `VimEnter` so `<leader>` expands to the user's
    /// `mapleader` rather than nvim's default, and carrying only the specs
    /// of features the session actually enabled: a disabled feature
    /// contributes nothing here, which is what leaves the user's own mapping
    /// on that key untouched.
    ///
    /// The `:View` command registers regardless of any enabled bit, so
    /// turning the default keys off never removes the way in.
    RegisterMappings {
        specs: Vec<MappingSpec>,
        channel_id: u64,
    },
    /// Registers the one autocmd group through which nvim tells view about
    /// state no UI event reports: a colorscheme switch, a diagnostic
    /// update, and the buffer/directory changes a branch indicator follows.
    /// Every callback notifies back over `channel_id`, view's own RPC
    /// channel.
    ///
    /// One group with several triggers rather than one registration per
    /// consumer: the registration is what a restarted engine loses, and
    /// three registrations are three chances for one of them to be missed
    /// and for its consumer to go quietly stale while the other two keep
    /// working. Cheap to keep whole -- the group clears itself on
    /// re-registration, so issuing it again is idempotent.
    ///
    /// Must be issued BEFORE `nvim_ui_attach` returns. nvim cannot begin
    /// sourcing the user's config until attach completes, and a config that
    /// sets a colorscheme fires `ColorScheme` while sourcing; a
    /// registration made afterwards misses that first switch entirely.
    RegisterBridge {
        channel_id: u64,
    },
    /// Registers the `:View` command and its line report again on this
    /// connection, the same chunk the attach runs, once the first `armed`
    /// lines a command hold armed have been submitted. A config that
    /// cleared view's autocmd group (`:autocmd! view_line_ran`) removed the
    /// report, and a hold a `:` line armed reaching its bound sends this.
    /// Where the report was gone, or no line is left waiting to report,
    /// nvim answers with [`Msg::LineReportRestored`].
    RestoreLineReport {
        armed: u64,
    },
    /// Injects view's `g:clipboard` provider, conditionally: the chunk (see
    /// `view-engine`'s `REGISTER_CLIPBOARD_CHUNK`) checks `vim.g.clipboard`
    /// and only installs view's dict when the user's config left it unset,
    /// so a user's own clipboard tool always wins. Issued after config
    /// sourcing has already run, which is exactly
    /// when the precedence check needs to happen -- unlike `RegisterBridge`,
    /// this cannot run ahead of `ui_attach`, because the fact it depends on
    /// (whether the user set `g:clipboard`) does not exist yet at that
    /// point. `channel_id` is view's own RPC channel, the same one every
    /// other registration here uses to target callbacks back at this
    /// connection.
    RegisterClipboard {
        channel_id: u64,
    },
    /// Enumerates listed, loaded buffers for `Source::Buffers`, tagged
    /// `generation` (`PickerState::generation` at the moment `update()`
    /// emitted this). Async like `GetDefaultHl`: the reply decodes on the
    /// reader thread and routes back as `Msg::PickerBuffers`. See
    /// `docs/picker-buffer-list-wire-capture.md` for the exact
    /// `nvim_exec_lua` chunk and its `buflisted`-filtered, error-degrades-
    /// to-empty contract.
    ListBuffers {
        generation: u64,
    },
    /// A request nvim answers once it has run the input sent ahead of it
    /// and every callback that input scheduled, behind a branch's replay,
    /// saying [`Msg::ReplayRan`] as its callback starts. A `settle` runs
    /// once the engine's startup has, saying [`Msg::SettleStarted`], and
    /// [`Msg::StartupPrompt`] first if that startup stopped at a prompt. It
    /// answers once every callback queued meanwhile has run and the
    /// language servers of the shown buffers have initialized, waiting on
    /// a server for half the time it carries at most, and says
    /// [`Msg::EngineSettled`] first. Work started after that is not waited
    /// for. The answer comes back as [`Msg::ReplayFlushed`] carrying
    /// `generation`, error or not.
    FlushReplay {
        generation: u64,
        settle: Option<Duration>,
    },
    /// Asks whether nvim is blocked on a prompt (`nvim_get_mode`, which
    /// nvim answers even then), for a flush `generation` whose callback
    /// has not started within its bound. Answered as
    /// [`Msg::ReplayBlocking`].
    ReplayBlocking {
        generation: u64,
    },
    /// Looks up `path`'s content through any loaded nvim buffer, for the
    /// picker preview pane, tagged `generation` (`PickerState::generation`
    /// at the moment `update()` emitted this). Async like `ListBuffers`:
    /// the reply decodes on the reader thread and routes back as
    /// `Msg::PickerPreviewReply`. See `docs/picker-preview-wire-capture.md`
    /// for the exact `nvim_exec_lua` chunk and its `loaded`-flagged,
    /// error-degrades-to-`loaded: false` contract -- nvim owns all buffer
    /// text, so a modified-but-unsaved buffer must answer with its
    /// modified content, never the still-unmodified file on disk.
    ///
    /// Only `line_count` lines of `path` from the 1-based `first_line` on
    /// are read, so a large file is never read whole. The reply carries
    /// exactly those lines, fewer where the file ends first, and the
    /// requester already knows which line it starts on.
    PreviewBufferWindow {
        path: String,
        first_line: u64,
        line_count: u64,
        generation: u64,
    },
    /// Reads `win`'s buffer lines, for a float view is withholding from
    /// the screen. Async like `PreviewBufferWindow`: the reply decodes on the
    /// reader thread and routes back as `Msg::FloatRows`.
    ///
    /// The lines are what decides whether the window is a complaint view
    /// has already taken into its own history or a window the user opened,
    /// so they are read before the close goes out.
    ReadFloatRows {
        win: u64,
    },
    /// Arms one float scan, for the moment view learns that a channel it
    /// owns is held by somebody else.
    ///
    /// The float scan is armed by editor transitions, and that reading is
    /// not one: the complaints the holder raised about view's own
    /// defaults are already on screen when it lands, and the next
    /// transition is `CursorHold` seconds later or the keystroke that
    /// closes the startup conflict window for good. This is what makes the
    /// take-down as prompt as the notice it belongs to.
    ///
    /// Fire-and-forget: the sightings arrive as `Msg::FloatObserved` like
    /// every other scan's.
    ScanFloats,
    /// Closes `win`, for a holder's own startup complaint whose text view
    /// has already taken into the notification history
    /// (`update::surface_conflict`, spec 5.5).
    ///
    /// The one call here that destroys a window rather than reconfiguring
    /// one, and it is bounded to that case by construction: it is issued
    /// only while the startup conflict window is open (no key typed yet,
    /// [`SurfaceConflicts::startup_window_open`](crate::native::surfaces::SurfaceConflicts::startup_window_open)),
    /// only for a float drawing on
    /// a surface a channel notice already accounts for, and only
    /// after that float's lines have crossed back as `Msg::FloatRows` and
    /// been recorded. Nothing is discarded -- the text is in the history
    /// ring before the close goes out, and the notice on screen says which
    /// key opens it.
    ///
    /// A close rather than a hide: a hidden window is one view then owes a
    /// show, and these windows are their own renderer's to manage -- a
    /// notifier's timer closes them, so a flag view set would outlive the
    /// session's interest in it with nothing to clear it.
    ///
    /// Fire-and-forget, at most once per window, and the chunk `pcall`s the
    /// close: a plugin's own timer can retire the float between the read
    /// and this call, and a bare notification's error would reach the user
    /// as a message about a window they never knew existed.
    CloseFloat {
        win: u64,
    },
    /// Opens `target`, a file the picker or the tree chose or a listed
    /// buffer, in the window `how` names, the cursor on its line when it
    /// has one. `claimed` lists the windows view paints a sidebar over. A
    /// file chosen while the cursor is in one of them opens in an ordinary
    /// window, or in a new one beside the sidebar when none is left.
    ///
    /// Async: nvim's answer comes back as [`Msg::PickedOpened`] carrying
    /// `generation`, the hold the input typed behind the open waits on.
    OpenPicked {
        target: crate::native::picker::Picked,
        how: OpenIn,
        claimed: Vec<crate::events::WinHandle>,
        generation: u64,
    },
    /// Lists `root` on the host the engine runs on, for the tree in a
    /// remote session. An empty `root` names the path the engine's session
    /// was started on, else the folder the engine started in, a relative one
    /// is taken from that folder, and one naming a file, written or not yet
    /// written, lists the folder holding it.
    ///
    /// Async: the answer comes back as [`Msg::FarTreeListing`] carrying
    /// `generation`.
    ListFarTree {
        generation: u64,
        root: String,
    },
    /// Lists `root` on the host the engine runs on for a remote session's
    /// Files picker, on [`RpcCall::ListFarTree`]'s terms.
    ///
    /// Async: the answer comes back as [`Msg::FarPickerFiles`] carrying
    /// `generation`.
    ListFarFiles {
        generation: u64,
        root: String,
    },
    /// Searches the files beneath `root` on the host the engine runs on
    /// for the literal text `needle`, for a remote session's live grep,
    /// ending whatever search an earlier generation started there. An
    /// empty `needle` ends that search and starts none.
    ///
    /// Async: the matches come back in batches as [`Msg::FarGrepLines`]
    /// carrying `generation`.
    FarGrep {
        generation: u64,
        root: String,
        needle: String,
    },
    /// Reads `line_count` lines of the file at `path` on the host the
    /// engine runs on from the 1-based `first_line` on, for the picker's
    /// preview of a far file no buffer holds.
    ///
    /// Async: the answer comes back as [`Msg::PickerPreviewFile`] carrying
    /// `generation`.
    FarPreviewWindow {
        generation: u64,
        path: String,
        first_line: u64,
        line_count: u64,
    },
    /// Reads the git status of `root` on the host the engine runs on, for
    /// the tree in a remote session, on [`RpcCall::ListFarTree`]'s terms
    /// for an empty `root`.
    ///
    /// Async: the answer comes back as [`Msg::TreeGitResult`] carrying
    /// `generation`.
    FarGitStatus {
        generation: u64,
        root: String,
    },
    /// Creates an empty file at `path` on the host the engine runs on, for
    /// the tree in a remote session, on `Effect::TreeCreateFile`'s terms:
    /// an existing path, a missing folder or a path outside `root` is
    /// refused.
    ///
    /// Async: the answer comes back as [`Msg::TreeCreateFileResult`]
    /// carrying `generation`.
    FarCreateFile {
        generation: u64,
        root: String,
        path: String,
    },
    /// Deletes the file at `path` on the host the engine runs on, for the
    /// tree in a remote session, on `Effect::TreeDeleteFile`'s terms: a
    /// folder, a missing path or a path outside `root` is refused.
    ///
    /// Async: the answer comes back as [`Msg::TreeDeleteFileResult`]
    /// carrying `generation`.
    FarDeleteFile {
        generation: u64,
        root: String,
        path: String,
    },
    /// Opens the file an agent's question is about with the cursor on its
    /// line: in the window already showing it, or where `open_target`
    /// names, never in one of the `claimed` windows. A modified buffer nvim
    /// cannot hide keeps its window and the file opens in a split.
    ///
    /// Async: nvim's answer comes back as [`Msg::PickedOpened`] carrying
    /// `generation`, as [`RpcCall::OpenPicked`]'s does.
    OpenFileAt {
        /// The absolute path, as the agent named it.
        path: String,
        /// The 1-based line, or `None` to leave the cursor where nvim puts
        /// it.
        line: Option<u32>,
        /// Where a file no window shows opens.
        open_target: ReviewOpenTarget,
        /// The windows view paints a sidebar over.
        claimed: Vec<crate::events::WinHandle>,
        /// The hold the keys typed behind the open wait on.
        generation: u64,
    },
    /// Opens a window for one of view's own surfaces: a scratch buffer no
    /// one can type into, split off the current window at `split`, `size`
    /// percent of the terminal wide or tall.
    ///
    /// Async like `ListBuffers`: the window handle nvim answers with comes
    /// back as [`Msg::NativeWindowOpened`] carrying the same `generation`,
    /// and that reply is what binds the handle to the surface. A call
    /// naming a surface whose window is already open enters that window
    /// and opens no second one, so one message is both "open it"
    /// and "go to it".
    OpenNativeWindow {
        /// The surface the window is for.
        surface: crate::native::geometry::NativeSurface,
        /// Which side of the current window it splits off.
        split: WinSplit,
        /// Its share of the terminal, in percent.
        size: u16,
        /// Echoed back on the reply, so a handle that arrives after the
        /// surface has been closed and reopened is dropped.
        generation: u64,
        /// Whether nvim's cursor moves into the new window. False for a
        /// surface nobody asked to visit -- a ring step carrying an
        /// already-open surface to `windowed`, or the palette's tile,
        /// which is a paint target and never a place the keyboard goes --
        /// so the open leaves `curwin` and the `wincmd p` target exactly
        /// where they were. True for a surface the user's own toggle key
        /// named, which is a place they asked to go.
        enter: bool,
    },
    /// Closes a window view opened for a surface of its own.
    CloseNativeWindow {
        /// The window, as nvim addresses it.
        win: u64,
    },
    /// Sets a window's width, its height, or both, in cells. The axis a
    /// windowed surface does not own is left alone, because nvim's own
    /// layout re-flows around every set, even one to the value it already
    /// holds.
    SetWindowSize {
        /// The window, as nvim addresses it.
        win: u64,
        /// Columns, or `None` to leave the width alone.
        width: Option<u16>,
        /// Rows, or `None` to leave the height alone.
        height: Option<u16>,
        /// The generation nvim reports back with the layout once it has
        /// set the size.
        generation: u64,
    },
    /// [`RpcCall::SetWindowSize`], with the cells the window gains or gives
    /// up shared over the other windows of its row or column: by count, as
    /// nvim's `<C-w>=` shares them, where they stand as it lays them out,
    /// and in proportion to their sizes otherwise. A bare set takes them
    /// all from the window beside it.
    SpreadWindowSize {
        /// The window, as nvim addresses it.
        win: u64,
        /// Columns, or `None` to leave the width alone.
        width: Option<u16>,
        /// Rows, or `None` to leave the height alone.
        height: Option<u16>,
        /// The generation nvim reports back with the layout once it has
        /// set the size.
        generation: u64,
    },
    /// Zooms nvim's current window to fill its tabpage, or puts the
    /// tabpage's windows back. The zoom saves the tabpage's layout first.
    /// Putting it back restores that layout when the tabpage's windows
    /// still stand in the same arrangement. Otherwise, and when the zoom
    /// finds the layout already zoomed, the windows are evened out the way
    /// `<C-w>=` does, with each window view opened for one of its own
    /// surfaces set to the size `sizes` carries: the window, its columns,
    /// and its rows, `None` to leave an axis alone.
    ZoomWindow {
        /// The generation nvim reports back with the layout once it has
        /// answered the press.
        generation: u64,
        /// Whether this puts the layout back. `false` zooms.
        restore: bool,
        /// Each surface window and the size the equalize sets it to.
        sizes: Vec<(u64, Option<u16>, Option<u16>)>,
    },
    /// Ends a [`RpcCall::ZoomWindow`] zoom that ended outside the press:
    /// the windows are evened out the way `<C-w>=` does, each surface
    /// window set to the size `sizes` carries and a window holding
    /// `winfixwidth` or `winfixheight` back at the size the zoom saved.
    /// The saved layout itself is never put back.
    EvenOutZoom {
        /// The generation nvim reports back with the layout once it has
        /// evened it out.
        generation: u64,
        /// Each surface window and the size the equalize sets it to.
        sizes: Vec<(u64, Option<u16>, Option<u16>)>,
    },
    /// Drops the layout a [`RpcCall::ZoomWindow`] zoom around `win` saved,
    /// once that zoom has ended without the second press.
    ForgetZoom {
        /// The window the zoom was made around, as nvim addresses it.
        win: u64,
    },
    /// Drops the note nvim keeps of the current tabpage's window sizes
    /// ahead of a screen resize or a tabpage entered, once no
    /// [`RpcCall::SpreadWindowSize`] follows it to read the note. A note
    /// taken at another screen size than `width` by `height` belongs to a
    /// later resize and stays.
    ForgetResize {
        /// The screen's width, in cells, the resize left.
        width: u16,
        /// The screen's height, in cells, the resize left.
        height: u16,
    },
    /// Moves the cursor back to the window it was in before this one
    /// (`:wincmd p`), which is what leaving a windowed surface means.
    FocusPreviousWindow,
    /// Asks nvim which window its cursor is in once everything sent ahead
    /// of this has run, answered as [`Msg::WindowLeft`]. Sent behind every
    /// request that may move the cursor out of a native window.
    ConfirmWindowLeave {
        /// The number the answer comes back with. Numbers rise in the order
        /// the requests are sent.
        seq: u64,
    },
    /// `:View window to_tabpage <N>`: moves `win` to tabpage `destination`,
    /// keeping its buffer, cursor and scroll view (see
    /// `view_engine::nvim_api::move_window_to_tabpage`'s own doc for the
    /// choreography and why the order matters).
    MoveWindowToTabpage {
        /// The window, as nvim addresses it.
        win: u64,
        /// The tabpage it goes to.
        destination: TabpageDestination,
    },
    /// `:View window fit`: widens or narrows nvim's current window to the
    /// longest line it shows, measured and resized inside nvim, since a
    /// line longer than the window reaches view already wrapped.
    FitWindow {
        /// The columns a gapped frame takes off each side of the slot,
        /// [`Look::inset`](crate::model::Look::inset)'s second half.
        inset_cols: u16,
    },
    /// `[ui] fit_active`'s fit of nvim's current window, as its entry fits
    /// it: left as it is on a tabpage whose zoom still stands, or where
    /// every other window is squeezed around it.
    FitEntered {
        /// As [`FitWindow`](Self::FitWindow)'s own.
        inset_cols: u16,
    },
    /// `[ui] fit_active`: fits every window the cursor moves into, the way
    /// [`FitWindow`](Self::FitWindow) fits one, or stops doing so.
    SetFitActive {
        /// Whether windows are fitted on entry.
        on: bool,
        /// As [`FitWindow`](Self::FitWindow)'s own, re-sent when the look
        /// changes it.
        inset_cols: u16,
    },
    /// Renames the file at `old_path` to `new_path` and, when a buffer is
    /// open for `old_path`, retargets that buffer onto the new path in the
    /// same call rather than leaving it pointing at a path that no longer
    /// exists. Tagged `generation` (`TreeState::generation` at the moment
    /// `update()` emitted this), answered by `Msg::TreeRenameReply`.
    ///
    /// Renaming a file with an open, modified buffer is exactly the case
    /// that must not orphan it: a plain `std::fs::rename` off the loop
    /// (rejected) moves the file nvim's in-memory buffer still names the
    /// old, now-nonexistent path under, so the next `:w` from that buffer
    /// would recreate the file at the old path instead of saving to the
    /// new one, silently splitting the file in two. See
    /// `docs/tree-rename-wire-capture.md` for the live capture proving
    /// `nvim_buf_set_name` retargets the buffer while preserving its
    /// modified flag and unsaved content verbatim, and for why the rename
    /// chunk itself refuses to overwrite an existing destination rather
    /// than silently replacing it (`vim.fn.rename`'s own behavior,
    /// confirmed live, if left unguarded).
    RenameFile {
        old_path: String,
        new_path: String,
        generation: u64,
    },
    /// Asks nvim for a new file's name: a blocked `vim.fn.input()`, primed
    /// with a `kind = "confirm"` `nvim_echo` so it arrives on the wire as
    /// the same `msg_show`/`cmdline_show` pair every other confirm-class
    /// prompt does (see `docs/tree-input-prompt-wire-capture.md`) and is
    /// picked up by the existing `PromptState` overlay machinery without any
    /// change to how a prompt is opened or painted -- only its answer routes
    /// somewhere new (`Msg::TreeCreatePromptReply`, via
    /// [`Waiter::CreatePrompt`](crate) in `view-engine`, rather than back
    /// into the engine as a keystroke). Async by construction, like
    /// `RenameFile`: issuing this never blocks the paint loop, however long
    /// the user takes to answer.
    TreeCreatePrompt {
        generation: u64,
    },
    /// Asks nvim for a rename target, on the same wire shape and async
    /// terms as [`RpcCall::TreeCreatePrompt`], pre-filled with
    /// `current_name` (`vim.fn.input`'s own `default` field) so renaming is
    /// an edit of the existing name rather than typing it from scratch.
    /// `old_path` is not sent over the wire at all -- it names nothing
    /// `vim.fn.input` needs -- but is carried on this call anyway so the
    /// executor has it to echo back once the reply arrives
    /// (`Msg::TreeRenamePromptReply::old_path`): the tree's selection cannot
    /// move while this prompt holds focus, but the reply itself carries only
    /// the typed name, with no path of its own for `update()` to resolve the
    /// rename against. Answered by `Msg::TreeRenamePromptReply`.
    TreeRenamePrompt {
        generation: u64,
        old_path: String,
        current_name: String,
    },
    /// Asks nvim to confirm deleting `path` via `vim.fn.confirm(prompt,
    /// "&Yes\n&No")`, reusing the already-proven `Answer::Choices` parsing
    /// path `PromptState` handles for `:confirm()` and the swapfile
    /// ATTENTION dialog -- no new prompt-state code needed for this one, only
    /// the async plumbing to route its choice back as
    /// `Msg::TreeDeleteConfirmReply`. Async on the same terms as
    /// `TreeCreatePrompt`.
    ///
    /// Before it ever offers that prompt, the engine-side chunk checks
    /// whether `path` (canonicalized, the same symlink-safe comparison
    /// `RENAME_CHUNK` uses) names a loaded buffer, and refuses outright
    /// (`DeleteConfirmOutcome::BufferOpen`) rather than asking a question
    /// whose "Yes" would delete a file nvim still owns a buffer for: buffer
    /// state lives in the engine, not here, so the check belongs where the
    /// state does.
    TreeDeleteConfirm {
        generation: u64,
        path: String,
    },
    /// Applies a batched set of line/column-range replacements to one buffer
    /// via `nvim_buf_set_text`, the only path that ever writes agent-proposed
    /// text (hard rule: nvim owns all buffer text). `undojoin` links this
    /// call onto the immediately preceding one in the same undo group, when
    /// there is one to join -- if nvim rejects the join (`E790`, issued
    /// right after an undo), the executor falls back to applying `edits`
    /// unjoined rather than dropping them, since a hunk the user just
    /// accepted must never silently vanish. Diff review issues exactly one
    /// hunk's edits per call, with `undojoin: true` for every accept after
    /// the first in a review and `false` for the first, which puts one undo
    /// entry behind a whole review rather than one per line-range within a
    /// hunk. Per-hunk stepping is not what `undojoin` can express: it
    /// merges into the previous entry by construction, so a chain of joined
    /// calls is one entry and a single `u` retracts the review.
    ///
    /// `edits` must be non-overlapping (see [`TextEdit`]'s own doc); the
    /// executor applies them in descending `(start_row, start_col)` order
    /// regardless of the order they are listed in, so an earlier-applied
    /// edit never shifts a later one's still-pending coordinates.
    BufSetText {
        buf: BufferHandle,
        edits: Vec<TextEdit>,
        undojoin: bool,
        /// The `b:changedtick` the caller computed these edits against, or
        /// `None` for a caller with no such expectation.
        ///
        /// Checked by nvim itself, in the same chunk that applies the
        /// edits, before the first one runs: a buffer whose tick has moved
        /// on holds text these row/column spans were never computed
        /// against, and applying them would write the caller's bytes over
        /// rows that are no longer the rows it read. The whole batch is
        /// then refused as a unit and answers `Msg::BufWriteRefused`
        /// instead -- nothing partial, since the check happens before any
        /// edit. Checking on this side of the wire could not close the
        /// race: the buffer can move between a check here and the apply
        /// there.
        expected_changedtick: Option<u64>,
        /// The issuing review's own generation, echoed back on
        /// `Msg::BufWriteRefused` so a refusal is answered by the review
        /// that asked for the write and never by a later one.
        generation: u64,
    },
    /// Subscribes to `buf`'s live edit stream via `nvim_buf_attach(buf,
    /// false, {})` -- `send_buffer: false` is load-bearing (see
    /// `docs/nvim-buf-attach-wire-capture.md` capture #1): it is what keeps
    /// attach itself from streaming the whole buffer as a first event, so
    /// event volume stays proportional to edit size rather than buffer
    /// size. Every subsequent `nvim_buf_lines_event` this buffer produces
    /// decodes to `Msg::BufTextChanged`, stamped with `generation` so the
    /// hunk-rebase state machine that asked for this attach can tell its
    /// own buffer's events apart from a concurrent diff-review session's
    /// events on a different buffer (capture #5) -- the same
    /// generation-stamping discipline `PickerState`/`TreeState` already use
    /// for their own async replies, applied here to a wire signal
    /// (`nvim_buf_lines_event`'s own `buf` field) that is already
    /// unambiguous on its own, not as a workaround for wire ambiguity.
    ///
    /// `buf` must be the buffer's real, resolved handle, never nvim's `0`
    /// ("current buffer") sentinel: every `nvim_buf_lines_event` this
    /// attach produces names the buffer by its actual number regardless of
    /// what was passed to `nvim_buf_attach` (capture #1's own
    /// `Ext(0,[1])`, for a buffer attached as `0`), so a generation
    /// recorded under the sentinel is never the key any event this attach
    /// produces can be looked up by.
    BufAttach {
        buf: BufferHandle,
        generation: u64,
    },
    /// Resolves `path` to the real buffer handle nvim holds it under,
    /// creating an unlisted, hidden buffer and loading its content when
    /// nvim has none for it yet, and answers `Msg::HiddenBufferLoaded`
    /// tagged with `generation`.
    ///
    /// Its own call rather than a field on `BufAttach`, because
    /// `BufAttach`'s own doc requires a real, resolved handle and this is
    /// the only thing that produces one: an agent proposes a diff against a
    /// *path* (`docs/acp-v1-wire-capture.md`'s `Diff` pin has no buffer
    /// identity in it at all), and nothing in the pure core can map that to
    /// a handle -- nvim owns buffer identity the same way it owns buffer
    /// text.
    ///
    /// Loading the buffer, not merely creating a handle for it, is the
    /// load-bearing half: `nvim_buf_attach` on an unloaded buffer
    /// subscribes to a buffer with no lines in it, so the first real edit
    /// would arrive as a change against text the review never anchored on.
    ///
    /// Every call against a given `path` increments that path's in-flight
    /// holder count on the engine side (creating the buffer only for the
    /// first holder; every later call finds and reuses it), and every
    /// holder owes exactly one paired [`RpcCall::ReleaseHidden`] once it no
    /// longer needs the buffer -- never a bare create/reuse flag, which
    /// would let two overlapping holders on the same path race each other's
    /// cleanup. See `docs/hidden-buffer-wire-capture.md`.
    LoadHidden {
        path: String,
        generation: u64,
        /// Half-open `[start, end)` row spans whose text the reply carries
        /// back in [`Msg::HiddenBufferLoaded`]'s `rows`, so a review can
        /// check its hunks against the buffer in the call that binds it.
        rows: Vec<(u32, u32)>,
    },
    /// Releases one hold this connection's `RpcCall::LoadHidden` acquired
    /// for `path`, decrementing that path's in-flight holder count and
    /// deleting the hidden buffer (`nvim_buf_delete`) iff the decrement
    /// brings it to zero -- never unconditionally, since another holder on
    /// the same path may still need it. Fire-and-forget like
    /// [`RpcCall::BufDetach`]: the caller already knows its own hold ended,
    /// and nothing here answers a reply.
    ///
    /// A decrement-to-zero delete that the engine skips -- a buffer any
    /// window still shows, one this connection never created, or one nvim
    /// itself refuses over an unsaved edit still sitting in it -- is not an
    /// error this call surfaces: the hold is released either way, and the
    /// buffer -- unlisted, still loaded, holding whatever it held -- simply
    /// outlives this release rather than losing content nobody asked to
    /// discard. See `docs/hidden-buffer-wire-capture.md`.
    ReleaseHidden {
        path: String,
    },
    /// Unsubscribes from `buf`'s edit stream via `nvim_buf_detach`. After
    /// this, no further `Msg::BufTextChanged` reaches `update()` for `buf`
    /// (`docs/nvim-buf-attach-wire-capture.md` capture #4) -- a diff-review
    /// session that closes must not go on paying for events, and a stray
    /// `nvim_buf_lines_event` racing this call must not resurrect a rebase
    /// state machine the user already dismissed.
    ///
    /// `buf` carries the same real-handle requirement `BufAttach`'s own doc
    /// states -- it clears the connection's generation map by this exact
    /// key, which only ever holds real handles.
    BufDetach {
        buf: BufferHandle,
    },
    /// Draws the whole open review inside `buf`: every open hunk's
    /// deletions highlighted where they really are, its proposed lines as
    /// virtual lines beside them, and the review's buffer-local keys.
    ///
    /// Total and idempotent, never incremental: the call clears the
    /// review's extmark namespace before it sets anything, so what is on
    /// screen is a function of the payload alone and view's state and
    /// nvim's decoration cannot drift apart. That is also why there is no
    /// "update one hunk" call -- a partial one would have to be reconciled
    /// against whatever the last full one left behind.
    ///
    /// `focus` is the difference between the review coming to the user and
    /// the review repainting under them: true on open, on a hunk jump and
    /// on a promoted proposal, where `cursor_row` is where the cursor
    /// lands; false on every repaint a status change causes, which must
    /// never yank the cursor of someone who has scrolled away.
    ///
    /// `open_target` decides only the case where no window shows `buf` at
    /// all; a file the user already has open is always shown in the window
    /// that already has it.
    ///
    /// Fire-and-forget: nothing here answers a reply, and a decoration
    /// that fails to land is a repaint away from being correct again. The
    /// marks themselves are advisory -- nvim owns the text, and this call
    /// writes none of it.
    ReviewShow {
        buf: BufferHandle,
        marks: Vec<HunkMark>,
        cursor_row: u32,
        focus: bool,
        open_target: ReviewOpenTarget,
        /// The key each of [`crate::native::mappings::review_keys`] is
        /// set on, in its order, `[keys]` overrides applied.
        keys: Vec<String>,
    },
    /// Takes the review's decoration and its buffer-local keys back off
    /// `buf`, whichever way the review ended. Paired with
    /// [`RpcCall::ReviewShow`] exactly as [`RpcCall::BufDetach`] is paired
    /// with [`RpcCall::BufAttach`]: a buffer left decorated after its
    /// review is gone would offer keys that answer nothing.
    ReviewClear {
        buf: BufferHandle,
    },
    /// Draws the key legend [`RpcCall::ReviewShow`] last sent for `buf`
    /// again, fitted to the width each window showing it has now. Sent
    /// when a window grid view sizes inside nvim's layout changes width,
    /// which raises no event inside nvim. Changes nothing where the fit
    /// each window draws is the same, and does nothing for a buffer with no
    /// review drawn. Fire-and-forget, on [`RpcCall::ReviewShow`]'s terms.
    ReviewRefit {
        buf: BufferHandle,
    },
    /// Reads `buf`'s text for an agent's `fs/read_text_file`, answering
    /// `Msg::AiFsReadReply` correlated on `request_id`, which carries the
    /// generation of the `RpcCall::LoadHidden` the request rode.
    ///
    /// Names a buffer rather than a path because the resolve already
    /// happened: a `RpcCall::LoadHidden` ran first and took the hold this
    /// request rides, so re-resolving the path here would take a second
    /// hold nothing releases. That ordering is also what makes the read
    /// answer nvim's text rather than the file's -- the wire requires a
    /// read to include unsaved editor state (`docs/acp-v1-wire-capture.md`,
    /// `fs/read_text_file` case 4), and `LoadHidden` resolves onto a real
    /// window's own modified buffer when one exists.
    ///
    /// `line` is the wire's 1-based start line and `limit` its maximum line
    /// count, both `None` for the whole buffer; see
    /// `docs/acp-fs-wire-capture.md` case 2 for how each maps onto
    /// `nvim_buf_get_lines`'s 0-indexed, end-exclusive window and why
    /// `line: Some(0)` and `limit: Some(0)` are values rather than
    /// mistakes.
    AiFsRead {
        request_id: u64,
        buf: BufferHandle,
        line: Option<u32>,
        limit: Option<u32>,
    },
    /// Replaces `buf`'s whole text with `lines` and saves it, for an
    /// agent's `fs/write_text_file`, answering `Msg::AiFsWriteReply`
    /// correlated on `request_id`, which carries the generation of the
    /// `RpcCall::LoadHidden` the request rode.
    ///
    /// `expected_changedtick` is the tick the buffer had when this agent
    /// last read it through view, and is checked inside the same chunk
    /// that writes: a buffer changed since that read refuses the write with
    /// nothing written. `None` when the agent never read this buffer. In
    /// both cases the chunk refuses a buffer with unsaved changes, a
    /// read-only file and a file that changed on disk, unless the buffer
    /// already holds exactly what the agent writes.
    ///
    /// `eol` is whether the agent's `content` ended in a newline, which
    /// decides the byte the file ends with (`docs/acp-fs-wire-capture.md`
    /// case 7). The save is part of the call, not a separate step: the wire
    /// requires a write to create the file if it does not exist, and a
    /// buffer-only write to a path no window has open would be discarded
    /// with the hidden buffer the moment its hold is released.
    ///
    /// No `undojoin` field, unlike `BufSetText`: an agent-initiated write
    /// arrives at a moment the user did not choose, so it is always its own
    /// undo step and never chained onto whatever the user last typed
    /// (`docs/acp-fs-wire-capture.md` case 10).
    AiFsWrite {
        request_id: u64,
        buf: BufferHandle,
        lines: Vec<String>,
        eol: bool,
        expected_changedtick: Option<u64>,
    },
    /// Drives nvim's own out-of-band-write decision for every path in
    /// `paths`, correlated on `request_id` and answered by
    /// [`Msg::CheckTimeReply`]. Verified live against the pinned engine --
    /// see `docs/checktime-wire-capture.md` for the chunk this issues and
    /// the outcome each reply entry decodes into.
    ///
    /// Many paths per call, not one: the chunk resolves the loaded-buffer
    /// set once and answers every path from it, so a burst of external
    /// writes costs nvim's single-threaded main loop one pass over its
    /// buffers instead of one per write (capture doc, case 8).
    ///
    /// `force: false` is the watcher's own probe: a scoped, one-shot
    /// `FileChangedShell` handler answers the wire's own choice
    /// (`v:fcs_choice`) itself before ever issuing `:checktime`, so this
    /// never risks the blocking prompt an unhandled `FileChangedShell`
    /// produces against an attached UI (capture doc, case 0) -- nvim
    /// decides silent-reload vs. leave-untouched, never this call site.
    ///
    /// `force: true` is issued only in answer to the user's own "reload,
    /// discarding local edits" choice on an already-open conflict prompt,
    /// and always carries exactly one path: a bare second `:checktime`
    /// cannot re-drive a disposition nvim already made for the same mtime
    /// (capture doc, case 7's rejected attempt), so this instead issues an
    /// explicit `:edit!` against the resolved buffer, unconditionally
    /// re-reading its file.
    Checktime {
        request_id: u64,
        paths: Vec<String>,
        force: bool,
    },
    /// [`RpcCall::Checktime`]'s unforced probe over every buffer a window
    /// shows, for a focus gain: nvim names the paths in its answer, a
    /// [`Msg::CheckTimeReply`] numbered `request_id`, where the watcher's
    /// probe names them in the call.
    ChecktimeShown {
        request_id: u64,
    },
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// Batching is a transport decision and nothing else: a step has to
    /// name back the call it was made from, or a takeover performs
    /// something other than what its caller assembled. A variant added
    /// without a mapping cannot reach this test -- `into_call`'s match is
    /// exhaustive -- so this covers the mapping being right, not its
    /// existing.
    #[test]
    fn every_batchable_call_names_itself_back_from_its_step() {
        let calls = vec![
            RpcCall::HoldOption {
                name: "laststatus".to_string(),
                value: OptionValue::Int(0),
            },
            RpcCall::HoldWindowOption {
                name: "winbar".to_string(),
                value: OptionValue::Str(String::new()),
            },
            RpcCall::HoldNotify,
            RpcCall::RegisterClipboard { channel_id: 7 },
            RpcCall::RegisterMappings {
                specs: vec![MappingSpec {
                    feature: "picker",
                    lhs: std::borrow::Cow::Borrowed("<leader>ff"),
                    verb: "files",
                    rhs: crate::native::mappings::Rhs::Invoke,
                }],
                channel_id: 7,
            },
        ];
        for call in calls {
            let step =
                TakeoverStep::from_call(&call).expect("every call here is one the batch carries");
            assert_eq!(step.into_call(), call);
        }
    }

    /// The carve-out the batch rests on: a call with no lua chunk behind it
    /// travels as its own message rather than as a step nobody runs.
    #[test]
    fn a_call_the_batch_has_no_chunk_for_is_refused() {
        assert!(TakeoverStep::from_call(&RpcCall::ClaimStdoutTty).is_none());
        assert!(TakeoverStep::from_call(&RpcCall::Redraw).is_none());
    }
}
