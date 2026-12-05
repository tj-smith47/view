//! The session DVR's core state: whether the session is being recorded, the
//! log of every input folded while it is, the frame each input followed,
//! the marks laid on the frame timeline, and the requests the loop carries
//! out on the recording's behalf.
//!
//! The painted frames themselves live with the terminal frontend. This
//! module holds no pixels, performs no I/O and hashes nothing.

use std::collections::{HashSet, VecDeque};
use std::ops::RangeInclusive;

use crate::msg::{Effect, Key, MouseInput, Msg, RpcCall};

/// The share of the recording's memory bound the input log reserves.
const ARENA_SHARE: usize = 8;

/// The arena bytes one log entry is reserved for. A key's notation is a
/// few bytes, so typing fills the entry list first and leaves the rest of
/// the arena to pastes.
const BYTES_PER_ENTRY: usize = 16;

/// The bytes the input log may hold, entry list and arena together, out of
/// a recording bound of `max_bytes`. The painted frames hold the rest.
#[must_use]
pub fn input_log_bytes(max_bytes: usize) -> usize {
    max_bytes / ARENA_SHARE
}

/// The keys the scrub bar names, each a key the scrub answers.
pub const SCRUB_HINT: &str = "q close  h/l frame  H/L 1s  g/G ends  b branch  e export";

/// The keys the bar names while a clip is shown, each a key the scrub
/// answers there.
pub const CLIP_HINT: &str = "q close  h/l frame  H/L 1s  g/G ends";

/// The longest symbol or mouse field a clip stores, in bytes.
pub const CLIP_FIELD_MAX: usize = 255;

/// What the thread doing the recording's file work answered.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DvrIoReply {
    /// The baselined files were hashed again.
    DiskChecked {
        /// The files whose bytes changed since their baseline.
        changed: Vec<String>,
        /// Whether the files live on a host this process cannot read.
        unverifiable: bool,
    },
    /// The recording was written as a clip.
    Exported {
        /// Where the clip was written.
        path: String,
        /// How many symbols were cut to [`CLIP_FIELD_MAX`] bytes.
        cut: usize,
    },
    /// An export was not started.
    Refused(ExportRefusal),
    /// A clip was read, and its frames wait for the loop to show them.
    ClipLoaded {
        /// The clip's file.
        path: String,
        /// The clip's oldest frames, left out to fit `[dvr] max_mb`.
        left_out: usize,
    },
    /// A branch being carried out off the loop moved on, and the loop
    /// takes its next step.
    Branching,
    /// A file operation failed.
    Failed {
        /// The verb that failed.
        verb: &'static str,
        /// What failed, naming the path.
        reason: String,
    },
}

/// Why an export was not started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExportRefusal {
    /// No frame has been recorded yet.
    NoFrame,
    /// An earlier export is still being written.
    Busy,
    /// The file thread's queue is full of other work.
    Queued,
    /// A copy of the newest frames would take the recording past its
    /// memory bound.
    OverBudget,
    /// The thread that writes clips is not running.
    NoWriter,
}

impl DvrIoReply {
    /// The notice the reply raises, `None` for one that raises none.
    #[must_use]
    pub fn notice(&self) -> Option<String> {
        Some(match self {
            // the frames a clip left out are on its bar while it is shown
            Self::DiskChecked { .. } | Self::ClipLoaded { .. } | Self::Branching => return None,
            Self::Exported { path, cut: 0 } => format!("view: DVR clip written: {path}"),
            Self::Exported { path, cut } => format!(
                "view: DVR clip written: {path} ({cut} symbols cut to {CLIP_FIELD_MAX} bytes)"
            ),
            Self::Refused(why) => match why {
                ExportRefusal::NoFrame => "view: DVR has no frame to export yet",
                ExportRefusal::Busy => {
                    "view: DVR export busy: the last clip is still being written"
                }
                ExportRefusal::Queued => {
                    "view: DVR export busy: file work is queued, try again in a moment"
                }
                ExportRefusal::OverBudget => {
                    "view: DVR cannot export: no room to copy the newest frames: raise [dvr] max_mb"
                }
                ExportRefusal::NoWriter => {
                    "view: DVR cannot export: its file thread is not running"
                }
            }
            .to_owned(),
            Self::Failed { verb, reason } => format!("view: DVR {verb} failed: {reason}"),
        })
    }
}

/// The kind of one recorded input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum InputKind {
    /// A key in nvim notation.
    Key,
    /// A bracketed paste.
    Paste,
    /// A mouse event.
    Mouse,
    /// A terminal resize.
    Resized,
}

/// A mark on the frame timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Marker {
    /// The engine was replaced after it died.
    EngineRestart,
    /// The session was branched from an earlier frame.
    Branch,
    /// A DVR verb ran.
    Invoke,
}

/// One move of the scrub cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScrubStep {
    /// This many frames, negative toward the oldest.
    Frames(i32),
    /// This many seconds, negative toward the oldest.
    Seconds(i32),
    /// The oldest retained frame.
    Oldest,
    /// The newest frame.
    Newest,
}

/// One recorded input as the export and the replay read it.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct RecordedInput<'a> {
    /// The newest frame painted before the input was folded.
    pub after_frame: u64,
    /// What the input was.
    pub kind: InputKind,
    /// The input's encoded bytes. A key is its notation, a paste its
    /// text, a resize the width then the height as little-endian `u16`s,
    /// and a mouse event the row and the column the same way followed by
    /// the button, action and modifier joined by NUL bytes.
    pub body: &'a [u8],
}

/// Work the recording needs done outside the fold.
#[derive(Debug)]
#[non_exhaustive]
pub enum DvrRequest {
    /// Hash the file at this path now, the first time a buffer shows it.
    Baseline(String),
    /// Hash every baselined file again and report which changed.
    DiskCheck,
    /// Write the recording as a clip, to this path or a derived one.
    Export(Option<String>),
    /// Open the clip at this path.
    Play(String),
    /// Replace the editor with one replayed up to a frame.
    Branch(BranchPlan),
}

/// What a branch replays into the fresh engine.
#[derive(Debug)]
#[non_exhaustive]
pub struct BranchPlan {
    /// The frame the branch starts from.
    pub at_frame: u64,
    /// The inputs folded before that frame, in fold order.
    pub replay: Vec<Msg>,
}

/// Why a recorded frame cannot be branched from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BranchRefusal {
    /// A later branch left the frame behind.
    Dead,
    /// The input log filled at this frame, before the one asked for.
    PastLog(u64),
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    kind: InputKind,
    after_frame: u64,
    start: u32,
    len: u32,
}

/// The session recording's core state. Off until [`Dvr::enable`].
#[derive(Debug, Default)]
pub struct Dvr {
    recording: bool,
    max_bytes: usize,
    scrub: Option<u64>,
    pending_moves: VecDeque<ScrubStep>,
    arena: Vec<u8>,
    entries: Vec<Entry>,
    overflowed_at: Option<u64>,
    last_frame: u64,
    markers: Vec<(u64, Marker)>,
    dead: Vec<RangeInclusive<u64>>,
    seen_paths: HashSet<String>,
    requests: VecDeque<DvrRequest>,
    /// The frame `b` asked to branch from, until the disk check answers.
    asked: Option<u64>,
    /// A confirmed branch waits for the loop, over the frame it branches
    /// from; input folded meanwhile is held to follow the replay.
    paused: bool,
    /// Whether a replayed input is being folded, which reaches no agent.
    replaying: bool,
    /// Whether a replay's inputs went to the engine and nvim has not yet
    /// answered the flush sent after the last of them.
    draining: bool,
    /// The flush whose answer ends the drain, once the closing resize is
    /// sent.
    flush: Option<u64>,
    /// The flush whose callback nvim has started, and the bound armed
    /// then, which replaces the one armed when the flush was sent.
    ran: Option<(u64, u64)>,
    /// The flushes, settles and bounds asked for so far, which numbers the
    /// next one.
    flushes: u64,
    /// A person's input folded while a branch is confirmed or a replay is
    /// owed.
    held: Vec<Msg>,
    /// The newest frame before each engine restart. Kept whole while
    /// frames are dropped, since a replay starts from the first input.
    restarts: Vec<u64>,
    /// A branch's recorded input, held until the replacement has started.
    replay: Vec<Msg>,
    /// How many of the replayed inputs, the newest the log holds, have not
    /// reached the engine yet. Input logged meanwhile goes ahead of them,
    /// since the engine gets it first.
    unfolded: usize,
    /// Whether a surface holds a replayed key as the start of a mapped
    /// sequence, which reaches the engine only once the sequence resolves.
    sequenced: bool,
    /// Whether this drain has said that it drops review and DVR verbs.
    told_drop: bool,
    /// Whether a key, paste or click of the person's was folded since this
    /// drain began.
    live_input: bool,
    /// Whether this drain has said that its replay outran a bound.
    told_slow: bool,
    /// Whether this branch has said that the replacement is slow to start.
    told_start: bool,
    /// The bound on the paint hold, armed at the confirm and never again.
    hold: Option<u64>,
    /// Whether that bound elapsed, which shows the frame with the wait.
    hold_over: bool,
    /// The frame the branch was confirmed from, shown while it waits.
    branch_at: u64,
    /// Whether `<C-c>` dropped the replay of a branch not yet staged.
    dropped: bool,
    /// How many bounds on the newest flush elapsed before nvim started its
    /// callback, nvim not being blocked on a prompt.
    busy_bounds: u32,
    /// The bound on the whole drain, armed with its first flush and never
    /// armed again.
    deadline: Option<u64>,
    /// The settle a staged replay waits on, from the replacement's attach
    /// until the replay is taken or abandoned.
    starting: Option<u64>,
    /// The ceiling on that wait, armed at the branch's first attach and
    /// never again, a restart included.
    ceiling: Option<u64>,
    /// The bound armed when the replacement's settle started running,
    /// past which the start is said to be slow.
    start_timer: Option<u64>,
    /// Whether the replacement has answered its settle, so the replay may
    /// be taken.
    settled: bool,
    /// Whether the launch has been asked to settle. Cleared when a
    /// replacement's replay is dropped before its settle was asked, so its
    /// attach asks one.
    launch_asked: bool,
    /// How long the launch's settle took from starting to run to its
    /// answer, once it has answered. Zero where its wait on a language server reached the cap.
    launch_settle: Option<std::time::Duration>,
    /// The prompt the launch stopped at while starting, if any.
    launch_prompt: Option<String>,
    /// The generation of the newest settle asked for, the launch's or a
    /// replacement's.
    settle_ask: Option<u64>,
    /// How many inputs the log held when the launch's settle started,
    /// which is where the launch's startup ended. Moved back to where a
    /// replacement's startup ended, when a branch from inside the startup
    /// had it answered by live input.
    launch_started_at: Option<usize>,
    /// How many of the confirmed branch's replayed inputs were logged
    /// before the launch's startup ended.
    answers: usize,
    /// How many replayed inputs go to a replacement stopped at the prompt
    /// the launch stopped at, ahead of its settle.
    release: usize,
    /// Whether the replay of the branch being started was dropped.
    abandoned: bool,
    /// Whether the replacement has flushed nothing since it took over.
    unflushed: bool,
    /// The clip the scrub shows in place of the recording.
    clip: Option<String>,
    /// How many of the clip's oldest frames did not fit `[dvr] max_mb`.
    clip_left_out: usize,
    /// A clip opened that the loop has not shown yet.
    clip_opened: bool,
    /// The clip being read, until its frames or its failure arrive.
    loading: Option<String>,
}

/// How long nvim has to answer a replay's flush before view asks again
/// and says the replay has not finished: a callback starved behind a
/// prompt, or a failed notify, is answered by the newer flush. Timed from
/// the flush's callback starting once nvim says it has, since the inputs
/// ahead of it run for as long as they take. It is also the shortest
/// bound a replacement's settle is held to ([`Dvr::start_bound_after`]).
pub const REPLAY_ANSWER_BOUND: std::time::Duration = std::time::Duration::from_secs(3);

/// How many times the launch's own settle a replacement is given to settle
/// in, since it starts the same config on the same machine.
const START_BOUND_SCALE: u32 = 3;

/// The longest start bound ([`Dvr::start_bound_after`]), whatever the
/// launch's own settle took, which caps the ceiling on a replacement's
/// start at [`BUSY_BOUND_CEILING`] times this.
pub const START_BOUND_MAX: std::time::Duration = std::time::Duration::from_secs(10);

/// How long a branch holds the screen from its confirm, whatever it waits
/// on. Past it, the frame stays on screen and its bar says what the branch
/// waits for and how many keys are queued behind it.
pub const HOLD_BOUND: std::time::Duration = REPLAY_ANSWER_BOUND.saturating_mul(2);

/// How many [`REPLAY_ANSWER_BOUND`]s a drain waits for nvim to start its
/// flush's callback while nvim is busy and blocked on no prompt, before it
/// says the replay has not finished and paints again. Also how many start
/// bounds ([`Dvr::start_bound_after`]) a replacement has, from its attach,
/// to answer its settle before its replay is abandoned.
pub const BUSY_BOUND_CEILING: u32 = 10;

/// The longest a drain holds paint, from its first flush, whatever nvim
/// answers meanwhile: one bound past the ceiling of busy bounds.
pub const DRAIN_BOUND: std::time::Duration =
    REPLAY_ANSWER_BOUND.saturating_mul(BUSY_BOUND_CEILING + 1);

/// What a bound that elapsed asks of the loop
/// ([`Dvr::note_unanswered`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Elapsed {
    /// Nothing: the bound is stale, or what it bounds was answered.
    Nothing,
    /// Whether nvim is blocked on a prompt, asked about flush `u64`, whose
    /// bound is armed again.
    AskBlocking(u64),
    /// The replay is slow; `true` the first time this drain says so.
    Slow(bool),
    /// The replacement's settle is slow to answer, and the replay still
    /// waits for it; `true` the first time this branch says so.
    SlowStart(bool),
    /// The replacement never answered its settle, so its replay was
    /// dropped.
    Abandoned,
    /// The bound on the paint hold elapsed, so the screen shows the wait.
    HoldOver,
}

/// What a branch waits on, as its bar says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BranchPhase {
    /// The fresh editor is being started.
    Starting,
    /// The recorded input is running in the fresh editor.
    Replaying,
    /// The replay was dropped, and the fresh editor has not drawn yet.
    Dropped,
}

impl BranchPhase {
    /// The phase in the bar's words.
    #[must_use]
    pub fn words(self) -> &'static str {
        match self {
            Self::Starting => "starting the editor",
            Self::Replaying => "replaying the recorded input",
            Self::Dropped => "the replay was dropped · starting the editor",
        }
    }
}

/// What the replacement's startup stopping at a prompt does to the replay
/// it waits on ([`Dvr::note_startup_prompt`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartupPrompt {
    /// Nothing: no replay waits on this engine.
    Ignored,
    /// The launch stopped at the same prompt, whose answer the recording
    /// holds, so the inputs logged before the launch's startup ended run
    /// now and answer it. The rest wait for the settle.
    Answered,
    /// The replay was dropped, along with the input made meanwhile, so the
    /// person answers the prompt.
    Abandoned {
        /// How many keys were typed meanwhile.
        keys: usize,
        /// How many pastes and clicks were made meanwhile.
        others: usize,
    },
}

impl Dvr {
    /// Starts recording, reserving the input log's whole share of
    /// `max_bytes` up front so no later input allocates.
    pub fn enable(&mut self, max_bytes: usize) {
        let entries = input_log_bytes(max_bytes) / (std::mem::size_of::<Entry>() + BYTES_PER_ENTRY);
        self.entries = Vec::with_capacity(entries);
        self.arena = Vec::with_capacity(entries * BYTES_PER_ENTRY);
        self.max_bytes = max_bytes;
        self.recording = true;
    }

    /// Starts recording as [`Self::enable`] does, logging the terminal's
    /// `size` first so every replay starts at the size the session did.
    pub fn enable_at(&mut self, max_bytes: usize, size: (u16, u16)) {
        self.enable(max_bytes);
        self.record(&Msg::Resized {
            width: size.0,
            height: size.1,
        });
    }

    /// Whether the session is being recorded.
    #[must_use]
    pub fn is_recording(&self) -> bool {
        self.recording
    }

    /// The memory bound recording was enabled with, input log and painted
    /// frames together. Zero while off.
    #[must_use]
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// The recorded frame shown while scrubbing, or `None` on the live
    /// screen.
    #[must_use]
    pub fn scrub_frame(&self) -> Option<u64> {
        self.scrub
    }

    /// Shows frame `seq`, the frame a [`ScrubStep`] resolved to. Ignored on
    /// the live screen.
    pub fn show(&mut self, seq: u64) {
        if self.scrub.is_some() {
            self.scrub = Some(seq);
        }
    }

    /// The oldest scrub move not taken yet.
    pub fn take_step(&mut self) -> Option<ScrubStep> {
        self.pending_moves.pop_front()
    }

    /// Freezes the screen on the newest recorded frame. Returns false, and
    /// stays live, when no frame has been recorded.
    pub(crate) fn open_scrub(&mut self) -> bool {
        if self.last_frame == 0 {
            return false;
        }
        self.scrub = Some(self.last_frame);
        self.pending_moves.clear();
        self.pending_moves.push_back(ScrubStep::Newest);
        true
    }

    /// Queues one move of the scrub cursor. A move of the same unit as the
    /// one queued last is added to it, so a burst of keys is one move.
    pub(crate) fn step(&mut self, step: ScrubStep) {
        let merged = match (self.pending_moves.back_mut(), step) {
            (Some(ScrubStep::Frames(n)), ScrubStep::Frames(m))
            | (Some(ScrubStep::Seconds(n)), ScrubStep::Seconds(m)) => {
                *n = n.saturating_add(m);
                true
            }
            _ => false,
        };
        if !merged {
            self.pending_moves.push_back(step);
        }
    }

    /// Returns to the live screen, closing any clip and ending a branch
    /// ask still waiting on its disk check. Returns whether a scrub was
    /// open.
    pub(crate) fn close_scrub(&mut self) -> bool {
        self.pending_moves.clear();
        self.clip = None;
        self.clip_left_out = 0;
        self.cancel_ask();
        self.scrub.take().is_some()
    }

    /// Shows the clip at `path`, read already, in the scrub on its newest
    /// frame, `left_out` of its oldest frames left behind.
    pub(crate) fn open_clip(&mut self, path: String, left_out: usize) {
        self.scrub = Some(self.scrub.unwrap_or(self.last_frame));
        self.pending_moves.clear();
        self.pending_moves.push_back(ScrubStep::Newest);
        self.clip = Some(path);
        self.clip_left_out = left_out;
        self.clip_opened = true;
        self.loading = None;
    }

    /// The clip being read, `None` when no read is in flight.
    #[must_use]
    pub(crate) fn loading(&self) -> Option<&str> {
        self.loading.as_deref()
    }

    /// Ends the read in flight, which failed.
    pub(crate) fn end_load(&mut self) {
        self.loading = None;
    }

    /// The file of the clip the scrub shows, `None` while it shows the
    /// recording or the live screen.
    #[must_use]
    pub fn clip(&self) -> Option<&str> {
        self.clip.as_deref()
    }

    /// How many of the shown clip's oldest frames did not fit `[dvr]
    /// max_mb`, zero while no clip is shown.
    #[must_use]
    pub fn clip_left_out(&self) -> usize {
        self.clip_left_out
    }

    /// Whether a clip was opened since the last call, once.
    pub fn take_opened_clip(&mut self) -> bool {
        std::mem::take(&mut self.clip_opened)
    }

    /// Queues a read of the clip at `path`, which is loading until
    /// [`Self::open_clip`] or [`Self::end_load`].
    pub(crate) fn request_play(&mut self, path: String) {
        self.loading = Some(path.clone());
        self.requests.push_back(DvrRequest::Play(path));
    }

    /// Marks the newest frame as the one a DVR verb ran on.
    pub(crate) fn mark_invoke(&mut self) {
        if self.recording {
            self.markers.push((self.last_frame, Marker::Invoke));
        }
    }

    /// Notes that frame `seq` is the newest recorded frame, with `oldest` the
    /// oldest frame still retained. Marks on frames no longer retained are
    /// dropped.
    pub fn note_frame(&mut self, seq: u64, oldest: u64) {
        self.last_frame = seq;
        self.markers.retain(|(frame, _)| *frame >= oldest);
        self.dead.retain(|range| *range.end() >= oldest);
    }

    /// Marks the newest frame as the last one the dead engine drew.
    /// A drain ends with it, since the dead engine answers no flush, and a
    /// staged replay waits for the replacement's own settle.
    pub fn note_restart(&mut self) {
        self.end_drain();
        self.settled = false;
        if self.recording {
            self.markers.push((self.last_frame, Marker::EngineRestart));
            self.restarts.push(self.last_frame);
        }
    }

    /// Asks to branch from frame `at`: queues the disk check the prompt
    /// reads, or says why the frame cannot be reproduced.
    pub(crate) fn ask_branch(&mut self, at: u64) -> Result<(), BranchRefusal> {
        if self.dead.iter().any(|range| range.contains(&at)) {
            return Err(BranchRefusal::Dead);
        }
        if let Some(full) = self.overflowed_at.filter(|full| at > *full) {
            return Err(BranchRefusal::PastLog(full));
        }
        self.asked = Some(at);
        self.requests.push_back(DvrRequest::DiskCheck);
        Ok(())
    }

    /// The frame a branch was asked from, once, when its disk check answers.
    pub(crate) fn take_asked(&mut self) -> Option<u64> {
        self.asked.take()
    }

    /// Ends a branch ask, so its disk check raises no confirm.
    pub(crate) fn cancel_ask(&mut self) {
        self.asked = None;
    }

    /// Whether a branch waits on its disk check.
    #[must_use]
    pub fn is_asking(&self) -> bool {
        self.asked.is_some()
    }

    /// How many engine restarts happened before frame `at`, which a replay
    /// into one engine does not reproduce.
    #[must_use]
    pub fn restarts_before(&self, at: u64) -> usize {
        self.restarts.iter().filter(|frame| **frame < at).count()
    }

    /// Queues the branch from frame `at`, replaying the inputs folded
    /// before it. Logs no input until [`Self::branched`]. Returns the
    /// generation of the bound on the paint hold ([`HOLD_BOUND`]).
    pub(crate) fn confirm_branch(&mut self, at: u64) -> u64 {
        let replay = self.replay_until(at);
        self.paused = true;
        self.dropped = false;
        self.abandoned = false;
        self.hold_over = false;
        self.branch_at = at;
        self.flushes += 1;
        self.hold = Some(self.flushes);
        self.requests.push_back(DvrRequest::Branch(BranchPlan {
            at_frame: at,
            replay,
        }));
        self.flushes
    }

    /// Whether a confirmed branch waits for the loop.
    #[must_use]
    pub fn is_branching(&self) -> bool {
        self.paused
    }

    /// Settles the log once the editor was replaced from frame `at`, with
    /// `replay` to fold once the replacement has started. The log keeps
    /// the inputs folded before `at`, and the frames after `at` can no
    /// longer be branched from.
    pub fn branched(&mut self, at: u64, replay: Vec<Msg>) {
        self.answers = self.launch_started_at.map_or(replay.len(), |logged| {
            self.inputs()
                .take(logged)
                .take_while(|input| input.after_frame < at)
                .filter_map(rebuild)
                .count()
        });
        let kept = self
            .entries
            .iter()
            .take_while(|entry| entry.after_frame < at)
            .count();
        // an input logged ahead of a replayed one sits after it in the arena
        let end = self
            .entries
            .iter()
            .take(kept)
            .map(|entry| (entry.start + entry.len) as usize)
            .max()
            .unwrap_or(0);
        self.entries.truncate(kept);
        self.arena.truncate(end);
        self.overflowed_at = None;
        self.restarts.retain(|frame| *frame < at);
        if at < self.last_frame {
            self.dead.push(at + 1..=self.last_frame);
        }
        self.markers.push((self.last_frame, Marker::Branch));
        self.unfolded = 0;
        self.end_drain();
        self.told_drop = false;
        self.told_slow = false;
        self.told_start = false;
        self.settled = false;
        self.ceiling = None;
        self.release = 0;
        self.unflushed = true;
        self.replay = replay;
        self.paused = false;
        if std::mem::take(&mut self.dropped) {
            self.abandon_replay();
        }
    }

    /// The settle a staged replay waits on, and the generation of the bound
    /// on it, once the replacement has attached. `None` when no replay
    /// waits or the replacement has not attached yet.
    #[must_use]
    pub fn start_bound(&self) -> Option<u64> {
        self.starting
    }

    /// Asks the engine that has just attached to say when it has settled:
    /// for a staged replay, which waits on the answer, or for the launch,
    /// whose time to settle sizes [`Self::start_bound_after`]. Returns the
    /// settle's generation and whether a replay waits on it.
    pub(crate) fn ask_settle(&mut self) -> Option<(u64, bool)> {
        let replay = !self.replay.is_empty() && !self.settled;
        if !replay && (!self.recording || self.launch_asked) {
            return None;
        }
        self.launch_asked = true;
        self.flushes += 1;
        self.settle_ask = Some(self.flushes);
        if replay {
            self.starting = Some(self.flushes);
            self.start_timer = None;
        }
        Some((self.flushes, replay))
    }

    /// What asking the engine attached just now to settle owes the
    /// executor (`Self::ask_settle`): the settle, held to
    /// [`Self::start_bound_after`], and at a branch's first attach the
    /// ceiling on its replay's wait, [`BUSY_BOUND_CEILING`] times that,
    /// measured from here. A replacement restarted before it settled is
    /// held to the same ceiling. The start bound itself is measured from
    /// the settle starting to run (`Self::note_settle_started`), once
    /// the engine's startup has run. Every attach asks it once its replay,
    /// if any, is staged, whoever performed the attach.
    pub fn settle_attached(&mut self) -> Vec<Effect> {
        let after = self.start_bound_after();
        let Some((generation, replay)) = self.ask_settle() else {
            return Vec::new();
        };
        let mut effects = vec![Effect::Rpc(RpcCall::FlushReplay {
            generation,
            settle: Some(after),
        })];
        if replay && self.ceiling.is_none() {
            self.flushes += 1;
            self.ceiling = Some(self.flushes);
            effects.push(Effect::ScheduleReplayBound {
                after: after.saturating_mul(BUSY_BOUND_CEILING),
                generation: self.flushes,
            });
        }
        effects
    }

    /// Notes that an engine started running settle `generation`, noting
    /// how many inputs the log holds, since its startup has ended. The
    /// log holds the replayed prefix and the input typed into the
    /// replacement since, so the earlier of the two ends stands. Returns
    /// the generation of the start bound armed from here, once, when a
    /// staged replay waits on that settle.
    pub(crate) fn note_settle_started(&mut self, generation: u64) -> Option<u64> {
        if self.settle_ask == Some(generation) {
            let logged = self.entries.len();
            self.launch_started_at =
                Some(self.launch_started_at.map_or(logged, |at| at.min(logged)));
        }
        if self.starting != Some(generation) || self.start_timer.is_some() {
            return None;
        }
        self.flushes += 1;
        self.start_timer = Some(self.flushes);
        Some(self.flushes)
    }

    /// Notes that the engine settled `after` its settle started, `capped` when its
    /// wait on a language server reached the cap, and the prompt its
    /// startup stopped at, if any. The first reading is the launch's, which
    /// a replacement's bound is scaled from, and a capped one scales
    /// nothing.
    pub(crate) fn note_settled_after(
        &mut self,
        after: std::time::Duration,
        capped: bool,
        prompted: Option<String>,
    ) {
        if self.launch_settle.is_none() {
            self.launch_settle = Some(if capped {
                std::time::Duration::ZERO
            } else {
                after
            });
            self.launch_prompt = prompted;
        }
    }

    /// Notes that the engine answering settle `generation` stopped at a
    /// `kind` of prompt while starting. When the launch stopped at the same
    /// kind, the recording holds its answer among the inputs logged before
    /// the launch's startup ended, and those run into the prompt now. The
    /// rest wait for the settle, which runs once the startup has, so they
    /// reach the callbacks the startup queued as the recorded ones did.
    /// Otherwise the replay is dropped, with the keys typed meanwhile,
    /// which were typed at the frame.
    pub(crate) fn note_startup_prompt(&mut self, generation: u64, kind: &str) -> StartupPrompt {
        if self.starting != Some(generation) || !self.has_replay() {
            return StartupPrompt::Ignored;
        }
        if self.launch_prompt.as_deref() == Some(kind) {
            if self.answers < self.replay.len() {
                self.release = self.answers;
            } else {
                self.settled = true;
            }
            return StartupPrompt::Answered;
        }
        self.abandon_replay();
        let keys = self.held_keys();
        let others = self.held.len() - keys;
        self.held.clear();
        StartupPrompt::Abandoned { keys, others }
    }

    /// Drops the replay of the branch being started, for `<C-c>`: the
    /// staged one, or the one the loop has yet to stage. The input held
    /// behind it goes to the editor as it started. Returns whether a
    /// replay was dropped.
    pub(crate) fn drop_replay(&mut self) -> bool {
        if self.has_replay() {
            self.abandon_replay();
            return true;
        }
        if self.paused && !self.dropped {
            self.dropped = true;
            return true;
        }
        false
    }

    /// How long a replacement has to settle, from its settle starting to
    /// run, before view says it is slow: three times the launch's own
    /// settle, between [`REPLAY_ANSWER_BOUND`] and [`START_BOUND_MAX`]. A
    /// launch whose wait on a language server reached the cap leaves it at
    /// [`REPLAY_ANSWER_BOUND`].
    #[must_use]
    pub fn start_bound_after(&self) -> std::time::Duration {
        let launch = self.launch_settle.unwrap_or_default();
        REPLAY_ANSWER_BOUND
            .max(launch.saturating_mul(START_BOUND_SCALE))
            .min(START_BOUND_MAX)
    }

    /// Whether a branch's replay waits for the replacement to start.
    #[must_use]
    pub fn has_replay(&self) -> bool {
        !self.replay.is_empty()
    }

    /// Whether input waits to reach the engine: a confirmed branch is
    /// replacing it, a replay is staged, or input held while a branch was
    /// confirmed or a replay was owed has not been sent yet.
    #[must_use]
    pub fn owes_input(&self) -> bool {
        self.paused || self.has_replay() || !self.held.is_empty()
    }

    /// Whether the replacement has answered the settle its replay waits
    /// on.
    #[must_use]
    pub fn settled(&self) -> bool {
        self.settled
    }

    /// Keeps `msg`, a person's input folded while a branch is confirmed or
    /// a replay is owed, to follow the replay into the engine.
    pub(crate) fn hold_live(&mut self, msg: Msg) {
        self.held.push(msg);
    }

    /// Ends a branch whose replacement could not start. The recording is
    /// left as it was, since the engine that follows is a restart of the
    /// timeline it describes, and the input held meanwhile goes to it.
    pub fn branch_failed(&mut self) {
        self.paused = false;
    }

    /// The replay a branch staged, to fold in order now, each input a
    /// [`Msg::Replayed`], followed by a resize to `size`, the terminal's
    /// size now, and the input a person typed while it was owed. The log
    /// holds the replayed inputs already, so folding them logs nothing.
    /// The replay drains from here until nvim answers the flush sent after
    /// its last input. With no replay owed, the input held alone.
    pub fn take_replay(&mut self, size: (u16, u16)) -> Vec<Msg> {
        let replay = std::mem::take(&mut self.replay);
        if replay.is_empty() {
            return std::mem::take(&mut self.held);
        }
        self.unfolded = replay.len();
        self.draining = true;
        self.live_input = false;
        self.flush = None;
        self.starting = None;
        self.start_timer = None;
        self.ceiling = None;
        let mut replay: Vec<Msg> = replay
            .into_iter()
            .map(|msg| Msg::Replayed(Box::new(msg)))
            .collect();
        replay.push(Msg::Resized {
            width: size.0,
            height: size.1,
        });
        replay.append(&mut self.held);
        replay
    }

    /// The replayed inputs that answer the prompt a replacement stopped at
    /// while starting (`Self::note_startup_prompt`), once, each a
    /// [`Msg::Replayed`]. The rest of the replay stays staged.
    pub fn take_answers(&mut self) -> Vec<Msg> {
        let release = std::mem::take(&mut self.release).min(self.replay.len());
        self.replay
            .drain(..release)
            .map(|msg| Msg::Replayed(Box::new(msg)))
            .collect()
    }

    /// Notes that an input went to the engine, `replayed` or not, asking
    /// for a flush behind it while the replay drains: behind the closing
    /// resize, and behind each replayed input a hold sent after it.
    pub(crate) fn note_sent(&mut self, msg: &Msg, replayed: bool) {
        if replayed {
            self.unfolded = self.unfolded.saturating_sub(1);
        } else if self.draining && matches!(msg, Msg::Key(_) | Msg::Paste(_) | Msg::Mouse(_)) {
            self.live_input = true;
        }
        let closing = !replayed && self.flush.is_none() && matches!(msg, Msg::Resized { .. });
        let late = replayed && self.flush.is_some();
        if self.draining && (closing || late) {
            self.ask_flush();
        }
    }

    /// The flush asked for last while the replay drains, whose answer ends
    /// it.
    #[must_use]
    pub fn flush(&self) -> Option<u64> {
        self.flush
    }

    /// How many flushes, settles and bounds have been asked for, which
    /// moves with each one.
    #[must_use]
    pub fn flushes(&self) -> u64 {
        self.flushes
    }

    fn ask_flush(&mut self) {
        self.flushes += 1;
        self.flush = Some(self.flushes);
        self.ran = None;
        self.busy_bounds = 0;
    }

    /// Notes that nvim started the callback of flush `generation`, every
    /// input ahead of it having run. Returns the generation of the bound
    /// that replaces the one armed when the flush was sent, when this is
    /// the flush whose answer ends the drain.
    pub(crate) fn note_ran(&mut self, generation: u64) -> Option<u64> {
        if !self.draining || self.flush != Some(generation) || self.ran.is_some() {
            return None;
        }
        self.flushes += 1;
        self.ran = Some((generation, self.flushes));
        Some(self.flushes)
    }

    /// Whether every replayed input has gone to the engine and the flush
    /// behind the last of them is `generation`.
    fn sent_all(&self, generation: u64) -> bool {
        self.flush == Some(generation) && self.unfolded == 0 && !self.sequenced
    }

    /// Notes nvim's answer to flush `generation`, which ends the drain
    /// when it is the newest one sent and no replayed input waits in a
    /// hold. The answer to the start's settle lets the replay be taken.
    pub(crate) fn note_flushed(&mut self, generation: u64) {
        if self.starting == Some(generation) {
            self.settled = true;
        } else if self.sent_all(generation) {
            self.end_drain();
        }
    }

    /// Notes that bound `generation` elapsed before the flush it bounds was
    /// answered. When that answer is the one that would end the drain and
    /// nvim has not started the flush's callback, asks whether nvim is
    /// blocked on a prompt, up to [`BUSY_BOUND_CEILING`] bounds. Otherwise
    /// asks a newer flush, since a replayed command may still be running in
    /// nvim, and says the replay is slow. The drain's own bound
    /// ([`DRAIN_BOUND`]) says it is slow whatever was answered. A start
    /// bound that elapsed before the replay was taken says the start is
    /// slow, and the replay still waits for the settle; the ceiling on that
    /// settle abandons the replay. The bound on the paint hold shows the
    /// wait.
    pub(crate) fn note_unanswered(&mut self, generation: u64) -> Elapsed {
        if self.hold == Some(generation) {
            self.hold_over = true;
            return Elapsed::HoldOver;
        }
        if self.starting.is_some() && self.start_timer == Some(generation) {
            return Elapsed::SlowStart(!std::mem::replace(&mut self.told_start, true));
        }
        if self.has_replay() && self.ceiling == Some(generation) {
            self.abandon_replay();
            return Elapsed::Abandoned;
        }
        if self.deadline == Some(generation) {
            if !self.draining || std::mem::replace(&mut self.told_slow, true) {
                return Elapsed::Nothing;
            }
            return Elapsed::Slow(true);
        }
        let flush = match self.ran {
            Some((flush, bound)) if bound == generation => flush,
            // the bound armed when the callback started stands for it
            Some((flush, _)) if flush == generation => return Elapsed::Nothing,
            _ => generation,
        };
        if !(self.draining && self.sent_all(flush)) {
            return Elapsed::Nothing;
        }
        if self.ran.is_none() {
            self.busy_bounds += 1;
            if self.busy_bounds < BUSY_BOUND_CEILING {
                return Elapsed::AskBlocking(flush);
            }
        }
        self.ask_flush();
        Elapsed::Slow(!std::mem::replace(&mut self.told_slow, true))
    }

    /// Notes whether nvim was `blocking` on a prompt when asked about flush
    /// `generation`. A prompt holds the flush's callback until it is
    /// answered, so the replay is said to be slow, as when its bound
    /// elapses after the callback started. Returns whether this is the
    /// drain's first such say.
    pub(crate) fn note_blocking(&mut self, generation: u64, blocking: bool) -> bool {
        let waiting = self.draining && self.ran.is_none() && self.sent_all(generation);
        if !(blocking && waiting) {
            return false;
        }
        self.ask_flush();
        !std::mem::replace(&mut self.told_slow, true)
    }

    /// Notes that a surface holds the key being folded as the start of a
    /// sequence, `carried` behind the keys it held already. A replayed key
    /// held there has not reached the engine, unless `untimed`, where only
    /// the person's next key sends it. A sequence that does not carry the
    /// held keys sent or dropped them, which asks for a flush behind them.
    pub(crate) fn hold_sequenced(&mut self, carried: bool, untimed: bool) {
        let held = self.sequenced;
        self.sequenced = !untimed && (self.replaying || (carried && held));
        if held && !self.sequenced && self.draining && self.flush.is_some() {
            self.ask_flush();
        }
    }

    /// Notes whether a surface still `holds` a sequence once a message is
    /// folded. An empty buffer sent or dropped every replayed key it held,
    /// which asks for a flush behind them.
    pub(crate) fn note_sequence(&mut self, holds: bool) {
        if holds || !std::mem::take(&mut self.sequenced) {
            return;
        }
        if self.draining && self.flush.is_some() {
            self.ask_flush();
        }
    }

    /// Whether a review or DVR verb dropped now is the drain's first,
    /// which says why it did nothing.
    pub(crate) fn first_drop(&mut self) -> bool {
        !std::mem::replace(&mut self.told_drop, true)
    }

    /// Arms the drain's own bound with its first flush. Returns its
    /// generation, once per drain.
    pub(crate) fn arm_deadline(&mut self) -> Option<u64> {
        if !self.draining || self.deadline.is_some() {
            return None;
        }
        self.flushes += 1;
        self.deadline = Some(self.flushes);
        self.deadline
    }

    /// Drops a staged replay whose replacement did not settle. The input
    /// held behind it goes to that editor as it started, which the
    /// recording marks as a restart, since a replay from a later frame
    /// does not reproduce it.
    fn abandon_replay(&mut self) {
        // dropped before the replacement was asked to settle: it is asked
        // all the same, since its startup's end is where a later branch's
        // answers stop
        if self.starting.is_none() {
            self.launch_asked = false;
        }
        self.replay.clear();
        self.release = 0;
        self.abandoned = true;
        self.starting = None;
        self.start_timer = None;
        self.ceiling = None;
        if self.recording {
            self.markers.push((self.last_frame, Marker::EngineRestart));
            self.restarts.push(self.last_frame);
        }
    }

    fn end_drain(&mut self) {
        self.draining = false;
        self.live_input = false;
        self.deadline = None;
        self.starting = None;
        self.start_timer = None;
        self.flush = None;
        self.ran = None;
        self.sequenced = false;
    }

    /// Whether a replay's inputs may still be running in the engine, so a
    /// review or DVR verb arriving now may be one of them.
    #[must_use]
    pub fn draining(&self) -> bool {
        self.draining
    }

    /// Whether a key, paste or click of the person's was folded since the
    /// replay began draining, so what nvim hands over now may be theirs.
    #[must_use]
    pub fn live_input_while_draining(&self) -> bool {
        self.draining && self.live_input
    }

    /// Whether the loop paints nothing: a branch's replay waits for the
    /// replacement to start or drains, inside [`HOLD_BOUND`] of the
    /// confirm, and the drain has not been reported slow. The fresh editor
    /// and the screen the replay passes through are never shown, and the
    /// frame that ends the hold shows where it landed.
    #[must_use]
    pub fn holds_paint(&self) -> bool {
        (self.has_replay() || self.draining) && !self.hold_over && !self.told_slow
    }

    /// What a confirmed branch waits on, and how many of the person's
    /// keys are queued behind it. `None` once the replay has finished,
    /// was dropped, or its drain was reported slow.
    #[must_use]
    pub fn branch_wait(&self) -> Option<(BranchPhase, usize)> {
        let phase = if (self.paused && self.dropped) || (self.abandoned && self.unflushed) {
            BranchPhase::Dropped
        } else if self.paused || self.has_replay() {
            BranchPhase::Starting
        } else if self.draining && !self.told_slow {
            BranchPhase::Replaying
        } else {
            return None;
        };
        Some((phase, self.held_keys()))
    }

    /// How many of the inputs held behind a branch are keys.
    fn held_keys(&self) -> usize {
        self.held
            .iter()
            .filter(|msg| matches!(msg, Msg::Key(_)))
            .count()
    }

    /// The frame shown in place of the live screen while the branch
    /// confirmed from it waits ([`Self::branch_wait`]): while the editor is
    /// being replaced, once [`HOLD_BOUND`] has passed, and after a dropped
    /// replay until the fresh editor draws, so the screen of the editor the
    /// branch stopped is never shown.
    #[must_use]
    pub fn waiting_frame(&self) -> Option<u64> {
        let (phase, _) = self.branch_wait()?;
        let shown = self.paused || self.hold_over || phase == BranchPhase::Dropped;
        shown.then_some(self.branch_at)
    }

    /// Notes that the engine flushed a redraw, which ends the wait on a
    /// fresh editor whose replay was dropped.
    pub fn note_engine_flush(&mut self) {
        self.unflushed = false;
    }

    /// Whether a replayed input is being folded.
    #[must_use]
    pub fn replaying(&self) -> bool {
        self.replaying
    }

    /// Notes whether a replayed input is being folded, returning what was
    /// noted before.
    pub(crate) fn set_replaying(&mut self, replaying: bool) -> bool {
        std::mem::replace(&mut self.replaying, replaying)
    }

    /// The oldest request the loop has not taken yet.
    pub fn take_request(&mut self) -> Option<DvrRequest> {
        self.requests.pop_front()
    }

    /// The recorded inputs, in the order they were folded.
    pub fn inputs(&self) -> impl Iterator<Item = RecordedInput<'_>> + '_ {
        self.entries.iter().map(|e| {
            let start = e.start as usize;
            RecordedInput {
                after_frame: e.after_frame,
                kind: e.kind,
                body: self
                    .arena
                    .get(start..start + e.len as usize)
                    .unwrap_or_default(),
            }
        })
    }

    /// The marks on the retained frames, oldest first.
    #[must_use]
    pub fn markers(&self) -> &[(u64, Marker)] {
        &self.markers
    }

    /// The frame ranges a branch abandoned, which no later branch may
    /// start from.
    #[must_use]
    pub fn dead(&self) -> &[RangeInclusive<u64>] {
        &self.dead
    }

    /// The frame the input log stopped at when it filled, if it has.
    #[must_use]
    pub fn overflowed_at(&self) -> Option<u64> {
        self.overflowed_at
    }

    /// Appends `msg` to the input log when it is an input, ahead of any
    /// replayed input the engine has not been sent yet. Allocates nothing:
    /// an input the reserved log cannot hold stops the log there.
    pub(crate) fn record(&mut self, msg: &Msg) {
        if !self.recording || self.paused || self.overflowed_at.is_some() {
            return;
        }
        let (kind, len) = match msg {
            Msg::Key(key) => (InputKind::Key, key.notation.len()),
            Msg::Paste(text) => (InputKind::Paste, text.len()),
            Msg::Mouse(m) => (
                InputKind::Mouse,
                4 + m.button.len() + m.action.len() + m.modifier.len() + 2,
            ),
            Msg::Resized { .. } => (InputKind::Resized, 4),
            _ => return,
        };
        let span = u32::try_from(self.arena.len())
            .ok()
            .zip(u32::try_from(len).ok());
        let Some((start, len)) = span.filter(|_| {
            self.arena.capacity() - self.arena.len() >= len
                && self.entries.len() < self.entries.capacity()
        }) else {
            self.overflowed_at = Some(self.last_frame);
            return;
        };
        match msg {
            Msg::Key(key) => self.arena.extend_from_slice(key.notation.as_bytes()),
            Msg::Paste(text) => self.arena.extend_from_slice(text.as_bytes()),
            Msg::Mouse(m) => {
                self.arena.extend_from_slice(&m.row.to_le_bytes());
                self.arena.extend_from_slice(&m.col.to_le_bytes());
                self.arena.extend_from_slice(m.button.as_bytes());
                self.arena.push(0);
                self.arena.extend_from_slice(m.action.as_bytes());
                self.arena.push(0);
                self.arena.extend_from_slice(m.modifier.as_bytes());
            }
            Msg::Resized { width, height } => {
                self.arena.extend_from_slice(&width.to_le_bytes());
                self.arena.extend_from_slice(&height.to_le_bytes());
            }
            _ => return,
        }
        let at = self.entries.len().saturating_sub(self.unfolded);
        // the inputs moved behind this one are sent after it, so they
        // follow the frame it followed
        for entry in self.entries.iter_mut().skip(at) {
            entry.after_frame = entry.after_frame.max(self.last_frame);
        }
        self.entries.insert(
            at,
            Entry {
                kind,
                after_frame: self.last_frame,
                start,
                len,
            },
        );
    }

    /// Queues an export of the recording to `path`, or to a path the loop
    /// derives. Returns false, queuing nothing, before the first frame.
    pub(crate) fn request_export(&mut self, path: Option<String>) -> bool {
        if self.last_frame == 0 {
            return false;
        }
        self.requests.push_back(DvrRequest::Export(path));
        true
    }

    /// Queues a baseline hash of `path` the first time it is seen while
    /// recording. A buffer holding no file has an empty path and is
    /// skipped.
    pub(crate) fn see_path(&mut self, path: &str) {
        if !self.recording || path.is_empty() || self.seen_paths.contains(path) {
            return;
        }
        self.seen_paths.insert(path.to_owned());
        self.requests
            .push_back(DvrRequest::Baseline(path.to_owned()));
    }

    /// The inputs folded before frame `at_frame` was painted, rebuilt as
    /// the messages they were recorded from.
    #[must_use]
    pub fn replay_until(&self, at_frame: u64) -> Vec<Msg> {
        self.inputs()
            .take_while(|input| input.after_frame < at_frame)
            .filter_map(rebuild)
            .collect()
    }
}

fn rebuild(input: RecordedInput<'_>) -> Option<Msg> {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let pair = |bytes: &[u8]| -> Option<(u16, u16)> {
        let a = u16::from_le_bytes([*bytes.first()?, *bytes.get(1)?]);
        let b = u16::from_le_bytes([*bytes.get(2)?, *bytes.get(3)?]);
        Some((a, b))
    };
    Some(match input.kind {
        InputKind::Key => Msg::Key(Key {
            notation: text(input.body),
        }),
        InputKind::Paste => Msg::Paste(text(input.body)),
        InputKind::Resized => {
            let (width, height) = pair(input.body)?;
            Msg::Resized { width, height }
        }
        InputKind::Mouse => {
            let (row, col) = pair(input.body)?;
            let mut parts = input.body.get(4..)?.split(|b| *b == 0).map(text);
            Msg::Mouse(MouseInput {
                button: parts.next()?,
                action: parts.next()?,
                modifier: parts.next()?,
                row,
                col,
            })
        }
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn key(notation: &str) -> Msg {
        Msg::Key(Key {
            notation: notation.to_owned(),
        })
    }

    fn mouse() -> Msg {
        Msg::Mouse(MouseInput {
            button: "left".to_owned(),
            action: "press".to_owned(),
            modifier: "C-".to_owned(),
            row: 3,
            col: 300,
        })
    }

    /// The notation of each key in `msgs`, which a replay folds.
    fn notations(msgs: Vec<Msg>) -> Vec<String> {
        msgs.into_iter()
            .map(|msg| match msg {
                Msg::Replayed(inner) => match *inner {
                    Msg::Key(key) => key.notation,
                    other => format!("not a key: {other:?}"),
                },
                other => format!("not replayed: {other:?}"),
            })
            .collect()
    }

    fn recording() -> Dvr {
        let mut dvr = Dvr::default();
        dvr.enable(64 * 1024);
        dvr
    }

    #[test]
    fn record_keeps_inputs_in_fold_order_with_the_frame_they_followed() {
        let mut dvr = recording();
        dvr.record(&key("i"));
        dvr.note_frame(1, 0);
        dvr.record(&Msg::Paste("pasted".to_owned()));
        dvr.record(&mouse());
        dvr.note_frame(2, 0);
        dvr.record(&Msg::Resized {
            width: 120,
            height: 40,
        });
        dvr.record(&Msg::RedrawReady);
        let seen: Vec<_> = dvr.inputs().map(|i| (i.after_frame, i.kind)).collect();
        assert_eq!(
            seen,
            [
                (0, InputKind::Key),
                (1, InputKind::Paste),
                (1, InputKind::Mouse),
                (2, InputKind::Resized),
            ]
        );
        let bodies: Vec<_> = dvr.inputs().map(|i| i.body.to_vec()).collect();
        assert_eq!(bodies[0], b"i");
        assert_eq!(bodies[1], b"pasted");
    }

    #[test]
    fn recording_never_grows_the_arena_past_its_reservation() {
        let mut dvr = Dvr::default();
        dvr.enable(8 * 64);
        let arena = dvr.arena.capacity();
        let entries = dvr.entries.capacity();
        dvr.note_frame(7, 0);
        for _ in 0..200 {
            dvr.record(&key("<C-x>"));
        }
        assert_eq!(dvr.arena.capacity(), arena);
        assert_eq!(dvr.entries.capacity(), entries);
        assert_eq!(dvr.overflowed_at(), Some(7));
        let before = dvr.inputs().count();
        dvr.note_frame(8, 0);
        dvr.record(&key("a"));
        assert_eq!(dvr.inputs().count(), before, "a full log stays stopped");
    }

    #[test]
    fn replay_until_rebuilds_the_messages_before_that_frame() {
        let mut dvr = recording();
        let originals = [
            key("<Esc>"),
            Msg::Paste("text".to_owned()),
            mouse(),
            Msg::Resized {
                width: 80,
                height: 24,
            },
        ];
        for (frame, msg) in originals.iter().enumerate() {
            dvr.note_frame(u64::try_from(frame).unwrap(), 0);
            dvr.record(msg);
        }
        let replay = dvr.replay_until(3);
        let shown = |msgs: &[Msg]| msgs.iter().map(|m| format!("{m:?}")).collect::<Vec<_>>();
        assert_eq!(shown(&replay), shown(&originals[..3]));
    }

    #[test]
    fn a_disabled_dvr_records_nothing() {
        let mut dvr = Dvr::default();
        dvr.record(&key("a"));
        dvr.note_restart();
        dvr.see_path("/a.rs");
        assert_eq!(dvr.inputs().count(), 0);
        assert!(dvr.markers().is_empty());
        assert!(dvr.take_request().is_none());
        assert!(dvr.overflowed_at().is_none());
    }

    #[test]
    fn the_input_log_stays_inside_its_share_of_the_bound() {
        assert_eq!(std::mem::size_of::<Entry>(), 24);
        for max_mb in [64, 4096] {
            let max_bytes = max_mb << 20;
            let mut dvr = Dvr::default();
            dvr.enable(max_bytes);
            let held = dvr.arena.capacity() + dvr.entries.capacity() * std::mem::size_of::<Entry>();
            assert!(
                held <= input_log_bytes(max_bytes),
                "{max_mb} MiB: the log holds {held} bytes"
            );
            assert!(
                held * 10 >= input_log_bytes(max_bytes) * 9,
                "{max_mb} MiB: {held}"
            );
        }
    }

    #[test]
    fn a_paste_larger_than_the_remaining_arena_is_refused() {
        let mut dvr = Dvr::default();
        dvr.enable(8 * 400);
        let arena = dvr.arena.capacity();
        assert!(dvr.entries.capacity() > 1, "the entry list has room left");
        dvr.note_frame(3, 0);
        dvr.record(&Msg::Paste("x".repeat(arena + 1)));
        assert_eq!(dvr.inputs().count(), 0);
        assert_eq!(dvr.overflowed_at(), Some(3));
        assert_eq!(dvr.arena.capacity(), arena);
    }

    #[test]
    fn a_branch_past_the_full_input_log_is_refused() {
        let mut dvr = Dvr::default();
        dvr.enable(8 * 64);
        dvr.note_frame(4, 0);
        for _ in 0..200 {
            dvr.record(&key("<C-x>"));
        }
        dvr.note_frame(9, 0);
        assert_eq!(dvr.ask_branch(5), Err(BranchRefusal::PastLog(4)));
        assert!(dvr.take_request().is_none());
        assert_eq!(dvr.ask_branch(4), Ok(()));
        assert!(matches!(dvr.take_request(), Some(DvrRequest::DiskCheck)));
        dvr.confirm_branch(4);
        dvr.branched(4, Vec::new());
        assert_eq!(dvr.overflowed_at(), None, "the log has room again");
        assert_eq!(dvr.inputs().count(), 0);
        dvr.record(&key("a"));
        assert_eq!(dvr.inputs().count(), 1);
    }

    #[test]
    fn a_branch_replays_the_resizes_and_ends_at_the_current_size() {
        let mut dvr = recording();
        dvr.note_frame(1, 0);
        dvr.record(&Msg::Resized {
            width: 100,
            height: 30,
        });
        dvr.record(&key("i"));
        dvr.note_frame(2, 0);
        dvr.confirm_branch(2);
        assert!(dvr.is_branching());
        dvr.record(&key("lost"));
        let plan = queued(&mut dvr);
        dvr.branched(plan.at_frame, plan.replay);
        dvr.hold_live(key("early"));
        assert_eq!(dvr.inputs().count(), 2, "a key typed meanwhile waits");
        let replay = dvr.take_replay((120, 40));
        let shown: Vec<_> = replay.iter().map(|m| format!("{m:?}")).collect();
        assert_eq!(shown.len(), 4, "{shown:?}");
        assert!(
            shown[2].contains("120") && shown[2].contains("40"),
            "{shown:?}"
        );
        assert!(shown[3].contains("early"), "{shown:?}");
        // as `update` folds them: a replayed input is logged already
        for msg in &replay {
            match msg {
                Msg::Replayed(inner) => dvr.note_sent(inner, true),
                msg => {
                    dvr.record(msg);
                    dvr.note_sent(msg, false);
                }
            }
        }
        let logged: Vec<_> = dvr.inputs().map(|i| i.body.to_vec()).collect();
        assert_eq!(logged.len(), 4, "the closing resize and the key are logged");
        assert_eq!(logged[2], [120, 0, 40, 0]);
        assert_eq!(logged[3], b"early", "in the order the engine got them");
        dvr.record(&key("j"));
        assert_eq!(dvr.inputs().count(), 5, "a key after the replay is logged");
    }

    /// The settle an attach's `effects` ask, and the ceiling they arm on
    /// it, if any.
    fn attach_generations(effects: &[Effect]) -> (u64, Option<u64>) {
        let settle = effects.iter().find_map(|effect| match effect {
            Effect::Rpc(RpcCall::FlushReplay {
                generation,
                settle: Some(_),
            }) => Some(*generation),
            _ => None,
        });
        let ceiling = effects.iter().find_map(|effect| match effect {
            Effect::ScheduleReplayBound { generation, .. } => Some(*generation),
            _ => None,
        });
        (settle.expect("the attach asks a settle"), ceiling)
    }

    /// Paint holds from the branch until the replacement settles or the
    /// bound armed at the confirm elapses, whichever comes first, and a
    /// slow start says so and holds on. Past that bound the frame shows
    /// with what the branch waits on. The replay waits for the settle
    /// either way, and is dropped at the ceiling.
    #[test]
    fn paint_holds_from_the_branch_until_the_replacement_settles_or_its_hold_elapses() {
        let cases = [
            (false, false, true),
            (true, false, true),
            (true, true, true),
            (false, true, false),
        ];
        for (slow, held_over, settles) in cases {
            let mut dvr = recording();
            dvr.note_frame(1, 0);
            dvr.record(&key("i"));
            dvr.note_frame(2, 0);
            let hold = dvr.confirm_branch(2);
            let plan = queued(&mut dvr);
            dvr.branched(plan.at_frame, plan.replay);
            assert!(
                dvr.holds_paint(),
                "the fresh editor shows before its replay"
            );
            assert_eq!(dvr.waiting_frame(), None, "the wait shows inside its hold");
            let (settle, ceiling) = attach_generations(&dvr.settle_attached());
            let ceiling = ceiling.expect("the replay's wait has a ceiling");
            assert_eq!(dvr.start_bound(), Some(settle));
            let timer = dvr.note_settle_started(settle).expect("the start bound");
            assert_eq!(dvr.note_settle_started(settle), None, "armed twice");
            if slow {
                assert_eq!(dvr.note_unanswered(timer), Elapsed::SlowStart(true));
                assert!(dvr.holds_paint(), "a slow start showed the fresh editor");
                assert_eq!(dvr.note_unanswered(timer), Elapsed::SlowStart(false));
                assert!(!dvr.settled(), "a slow start let the replay run");
            }
            if held_over {
                assert_eq!(dvr.note_unanswered(hold), Elapsed::HoldOver);
                assert!(!dvr.holds_paint(), "the screen stays frozen past its hold");
                assert_eq!(dvr.waiting_frame(), Some(2));
                assert_eq!(dvr.branch_wait(), Some((BranchPhase::Starting, 0)));
                assert!(dvr.has_replay(), "the hold dropped the replay");
            }
            if settles {
                dvr.note_flushed(settle);
                assert!(dvr.settled());
                assert!(!dvr.take_replay((120, 40)).is_empty());
                assert_eq!(dvr.start_bound(), None, "the start ended its bound");
                for stale in [timer, ceiling] {
                    assert_eq!(dvr.note_unanswered(stale), Elapsed::Nothing);
                }
                assert_eq!(dvr.holds_paint(), !held_over, "held_over={held_over}");
                assert_eq!(dvr.branch_wait(), Some((BranchPhase::Replaying, 0)));
            } else {
                assert_eq!(dvr.note_unanswered(ceiling), Elapsed::Abandoned);
                assert!(!dvr.has_replay(), "the replay outlived its ceiling");
                assert!(!dvr.holds_paint());
                assert_eq!(dvr.waiting_frame(), Some(2), "the stopped editor shows");
                assert_eq!(dvr.branch_wait(), Some((BranchPhase::Dropped, 0)));
                dvr.note_engine_flush();
                assert_eq!(dvr.waiting_frame(), None, "the frame outlived the wait");
                assert_eq!(dvr.restarts_before(u64::MAX), 1);
                assert_eq!(dvr.note_unanswered(ceiling), Elapsed::Nothing);
            }
        }
    }

    #[test]
    fn paint_holds_from_the_replay_until_its_last_flush_is_answered_or_slow() {
        for answered in [true, false] {
            let mut dvr = recording();
            dvr.note_frame(1, 0);
            dvr.record(&key("i"));
            dvr.note_frame(2, 0);
            dvr.confirm_branch(2);
            let plan = queued(&mut dvr);
            dvr.branched(plan.at_frame, plan.replay);
            for msg in &dvr.take_replay((120, 40)) {
                match msg {
                    Msg::Replayed(inner) => dvr.note_sent(inner, true),
                    msg => dvr.note_sent(msg, false),
                }
            }
            assert!(dvr.holds_paint(), "the drain shows its passage");
            let newest = dvr.flush().expect("a flush behind the replay");
            if answered {
                dvr.note_flushed(newest);
                assert!(!dvr.holds_paint(), "the answer left paint held");
            } else {
                assert_eq!(dvr.note_unanswered(newest), Elapsed::AskBlocking(newest));
                assert!(dvr.holds_paint(), "a busy engine released paint");
                assert!(dvr.note_blocking(newest, true), "a prompt says nothing");
                assert!(dvr.draining(), "a slow answer ends no drain");
                assert!(!dvr.holds_paint(), "the slow notice stays unpainted");
            }
        }
    }

    /// A drain whose flush nvim has not started, nvim blocked on no prompt,
    /// waits up to the ceiling of bounds and then says it is slow.
    #[test]
    fn a_busy_engine_holds_the_drain_up_to_the_ceiling_of_bounds() {
        let mut dvr = recording();
        dvr.note_frame(1, 0);
        dvr.record(&key("i"));
        dvr.note_frame(2, 0);
        dvr.confirm_branch(2);
        let plan = queued(&mut dvr);
        dvr.branched(plan.at_frame, plan.replay);
        for msg in &dvr.take_replay((120, 40)) {
            match msg {
                Msg::Replayed(inner) => dvr.note_sent(inner, true),
                msg => dvr.note_sent(msg, false),
            }
        }
        let newest = dvr.flush().expect("a flush behind the replay");
        for bound in 1..BUSY_BOUND_CEILING {
            assert_eq!(
                dvr.note_unanswered(newest),
                Elapsed::AskBlocking(newest),
                "bound {bound}"
            );
            assert!(!dvr.note_blocking(newest, false), "busy said slow");
            assert!(dvr.holds_paint(), "bound {bound} released paint");
        }
        assert_eq!(dvr.note_unanswered(newest), Elapsed::Slow(true));
        assert!(
            !dvr.holds_paint(),
            "the screen stays frozen past the ceiling"
        );
        assert!(
            !dvr.note_blocking(newest, true),
            "an answer about a flush asked again said slow twice"
        );
    }

    fn queued(dvr: &mut Dvr) -> BranchPlan {
        match dvr.take_request() {
            Some(DvrRequest::Branch(plan)) => Some(plan),
            _ => None,
        }
        .expect("a branch is queued")
    }

    fn resized(width: u16, height: u16) -> Msg {
        Msg::Resized { width, height }
    }

    /// Branches at `at` the way the loop does once the new engine has
    /// started at `size`, folding the replay into the log.
    fn branch_and_fold(dvr: &mut Dvr, at: u64, size: (u16, u16)) {
        dvr.confirm_branch(at);
        let plan = queued(dvr);
        dvr.branched(plan.at_frame, plan.replay);
        for msg in &dvr.take_replay(size) {
            dvr.record(msg);
        }
    }

    #[test]
    fn a_click_after_a_branch_replays_at_the_size_it_was_made_at() {
        let mut dvr = recording();
        dvr.note_frame(1, 0);
        dvr.record(&resized(100, 30));
        dvr.note_frame(2, 0);
        dvr.record(&resized(120, 40));
        dvr.note_frame(3, 0);
        branch_and_fold(&mut dvr, 2, (120, 40));
        dvr.record(&mouse());
        dvr.note_frame(4, 0);
        let replay: Vec<_> = dvr
            .replay_until(5)
            .iter()
            .map(|m| format!("{m:?}"))
            .collect();
        let click = replay.iter().position(|m| m.contains("Mouse")).unwrap();
        let size = replay[..click]
            .iter()
            .rfind(|m| m.contains("Resized"))
            .unwrap();
        assert!(size.contains("120") && size.contains("40"), "{replay:?}");
    }

    #[test]
    fn a_replay_with_no_resize_runs_at_the_launch_size() {
        let mut dvr = Dvr::default();
        dvr.enable_at(64 * 1024, (80, 24));
        dvr.note_frame(1, 0);
        dvr.record(&key("i"));
        dvr.note_frame(2, 0);
        dvr.record(&resized(120, 40));
        dvr.note_frame(3, 0);
        dvr.confirm_branch(2);
        let plan = queued(&mut dvr);
        let shown: Vec<_> = plan.replay.iter().map(|m| format!("{m:?}")).collect();
        assert_eq!(shown.len(), 2, "{shown:?}");
        assert!(
            shown[0].contains("80") && shown[0].contains("24"),
            "{shown:?}"
        );
    }

    #[test]
    fn a_failed_branch_leaves_the_recording_as_it_was() {
        let mut dvr = recording();
        dvr.note_frame(1, 0);
        dvr.record(&key("i"));
        dvr.note_frame(2, 0);
        dvr.record(&key("a"));
        dvr.note_frame(3, 0);
        dvr.confirm_branch(2);
        assert!(dvr.is_branching());
        dvr.branch_failed();
        assert!(!dvr.is_branching());
        assert!(!dvr.has_replay());
        assert_eq!(dvr.inputs().count(), 2);
        assert!(dvr.dead().is_empty());
        assert!(dvr.markers().is_empty());
        dvr.record(&key("x"));
        assert_eq!(dvr.inputs().count(), 3, "recording carries on");
    }

    /// After a dropped replay the frame the branch was confirmed from stays
    /// up, saying so, until the fresh editor draws: the screen of the
    /// editor the branch stopped is never shown. A drop before the editor
    /// is replaced, and one after its replay was staged, alike.
    #[test]
    fn the_stopped_editors_screen_never_shows_after_a_dropped_replay() {
        for staged in [false, true] {
            let mut dvr = recording();
            dvr.note_frame(1, 0);
            dvr.record(&key("i"));
            dvr.note_frame(2, 0);
            dvr.confirm_branch(2);
            assert_eq!(
                dvr.waiting_frame(),
                Some(2),
                "the frame waits from the confirm"
            );
            let plan = queued(&mut dvr);
            if !staged {
                assert!(dvr.drop_replay());
                assert_eq!(dvr.branch_wait(), Some((BranchPhase::Dropped, 0)));
                assert_eq!(dvr.waiting_frame(), Some(2));
            }
            dvr.branched(plan.at_frame, plan.replay);
            if staged {
                assert!(dvr.drop_replay());
            }
            assert!(
                !dvr.has_replay(),
                "staged={staged}: the replay outlived the drop"
            );
            assert!(!dvr.holds_paint(), "staged={staged}");
            assert_eq!(dvr.branch_wait(), Some((BranchPhase::Dropped, 0)));
            assert_eq!(
                dvr.waiting_frame(),
                Some(2),
                "staged={staged}: the stopped editor shows"
            );
            dvr.note_engine_flush();
            assert_eq!(dvr.branch_wait(), None, "staged={staged}");
            assert_eq!(
                dvr.waiting_frame(),
                None,
                "staged={staged}: the fresh editor is hidden"
            );
        }
    }

    /// A branch from inside the launch's startup prompt, whose replacement
    /// is answered by fewer keys than the launch was, moves the startup's
    /// end to the replacement's: a second branch releases only the keys
    /// that answered the prompt, and the ones typed after wait for the
    /// settle.
    #[test]
    fn a_second_branch_answers_the_prompt_with_the_keys_of_the_startup_it_follows() {
        let mut dvr = recording();
        let (launch, _) = attach_generations(&dvr.settle_attached());
        for (frame, typed) in ["y", "e", "s", "<CR>"].into_iter().enumerate() {
            dvr.record(&key(typed));
            dvr.note_frame(frame as u64 + 1, 0);
        }
        let _ = dvr.note_settle_started(launch);
        dvr.note_settled_after(
            std::time::Duration::from_millis(100),
            false,
            Some("input".into()),
        );
        dvr.confirm_branch(1);
        let plan = queued(&mut dvr);
        dvr.branched(plan.at_frame, plan.replay);
        let (first, _) = attach_generations(&dvr.settle_attached());
        assert_eq!(
            dvr.note_startup_prompt(first, "input"),
            StartupPrompt::Answered
        );
        assert_eq!(notations(dvr.take_answers()), Vec::<String>::new());
        assert!(dvr.settled(), "a replay of answers alone waited");
        let _ = dvr.take_replay((80, 24));
        dvr.note_sent(&key("y"), true);
        dvr.record(&key("<CR>"));
        dvr.note_frame(5, 0);
        let _ = dvr.note_settle_started(first);
        for (frame, typed) in ["O", "x"].into_iter().enumerate() {
            dvr.record(&key(typed));
            dvr.note_frame(frame as u64 + 6, 0);
        }
        dvr.confirm_branch(7);
        let plan = queued(&mut dvr);
        assert_eq!(plan.replay.len(), 4);
        dvr.branched(plan.at_frame, plan.replay);
        let (second, _) = attach_generations(&dvr.settle_attached());
        assert_eq!(
            dvr.note_startup_prompt(second, "input"),
            StartupPrompt::Answered
        );
        assert_eq!(notations(dvr.take_answers()), ["y", "<CR>"]);
        assert!(
            !dvr.settled(),
            "O and x ran ahead of the startup's callbacks"
        );
    }

    /// A replay dropped before its replacement attached still has the
    /// replacement asked to settle, so the end of its startup is where a
    /// later branch's answers stop, and keys typed after it are no answers.
    #[test]
    fn a_replay_dropped_before_the_attach_still_moves_the_startup_end() {
        let mut dvr = recording();
        let (launch, _) = attach_generations(&dvr.settle_attached());
        for (frame, typed) in ["y", "e", "s", "<CR>"].into_iter().enumerate() {
            dvr.record(&key(typed));
            dvr.note_frame(frame as u64 + 1, 0);
        }
        let _ = dvr.note_settle_started(launch);
        dvr.note_settled_after(
            std::time::Duration::from_millis(100),
            false,
            Some("input".into()),
        );
        dvr.confirm_branch(1);
        let plan = queued(&mut dvr);
        dvr.branched(plan.at_frame, plan.replay);
        assert!(dvr.drop_replay(), "the staged replay is dropped");
        let (first, replay) = attach_generations(&dvr.settle_attached());
        assert_eq!(replay, None, "a dropped replay arms no ceiling");
        dvr.record(&key("<CR>"));
        dvr.note_frame(5, 0);
        let _ = dvr.note_settle_started(first);
        for (frame, typed) in ["O", "x"].into_iter().enumerate() {
            dvr.record(&key(typed));
            dvr.note_frame(frame as u64 + 6, 0);
        }
        dvr.confirm_branch(7);
        let plan = queued(&mut dvr);
        dvr.branched(plan.at_frame, plan.replay);
        let (second, _) = attach_generations(&dvr.settle_attached());
        assert_eq!(
            dvr.note_startup_prompt(second, "input"),
            StartupPrompt::Answered
        );
        assert_eq!(notations(dvr.take_answers()), ["y", "<CR>"]);
        assert!(
            !dvr.settled(),
            "O and x ran ahead of the startup's callbacks"
        );
    }

    /// A replacement stopped at the prompt the launch stopped at gets the
    /// inputs logged before the launch's startup ended, which answered it,
    /// and the rest wait for its settle. A branch from inside the launch's
    /// startup is all answers, and runs once the prompt is noted.
    #[test]
    fn a_shared_startup_prompt_gets_only_the_inputs_typed_before_the_launch_started() {
        for (typed_after, branch_at) in [(true, 3), (false, 2)] {
            let mut dvr = recording();
            let launch = dvr.settle_attached();
            let (settle, _) = attach_generations(&launch);
            dvr.record(&key("yes"));
            dvr.record(&key("<CR>"));
            dvr.note_frame(1, 0);
            assert_eq!(
                dvr.note_settle_started(settle),
                None,
                "the launch armed a bound"
            );
            dvr.note_settled_after(
                std::time::Duration::from_millis(100),
                false,
                Some("input".into()),
            );
            if typed_after {
                dvr.record(&key("O"));
            }
            dvr.note_frame(2, 0);
            dvr.record(&key("x"));
            dvr.note_frame(3, 0);
            dvr.confirm_branch(branch_at);
            let plan = queued(&mut dvr);
            let replayed = plan.replay.len();
            dvr.branched(plan.at_frame, plan.replay);
            let (generation, _) = attach_generations(&dvr.settle_attached());
            assert_eq!(
                dvr.note_startup_prompt(generation, "input"),
                StartupPrompt::Answered
            );
            let answers: Vec<String> = dvr
                .take_answers()
                .into_iter()
                .map(|msg| match msg {
                    Msg::Replayed(inner) => match *inner {
                        Msg::Key(key) => key.notation,
                        other => format!("not a key: {other:?}"),
                    },
                    other => format!("not replayed: {other:?}"),
                })
                .collect();
            if typed_after {
                assert_eq!(answers, ["yes", "<CR>"]);
                assert!(
                    !dvr.settled(),
                    "the rest ran ahead of the startup's callbacks"
                );
                assert!(dvr.take_answers().is_empty(), "the answers went twice");
                assert_eq!(replayed - answers.len(), 2, "O and x stay staged");
                dvr.note_flushed(generation);
                assert!(dvr.settled());
                assert!(!dvr.take_replay((80, 24)).is_empty());
            } else {
                assert!(answers.is_empty(), "{answers:?}");
                assert!(
                    dvr.settled(),
                    "a replay of answers alone waited for the settle"
                );
            }
        }
    }
}
