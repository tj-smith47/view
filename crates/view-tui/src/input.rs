//! The pollable terminal-input handle for the unix runtime loop: exposes
//! the terminal's read fd (and a SIGWINCH self-pipe) for *readiness*
//! polling, plus the non-blocking drain that turns ready bytes into core
//! [`Msg`]s. Only the readiness facts ever leave this crate -- every read
//! and every byte of key decode happens here, behind the same
//! only-view-tui-touches-the-terminal boundary the paint path keeps.
//!
//! This replaces a dedicated input thread blocked in
//! `crossterm::event::read()`: with the runtime loop sleeping in an fd
//! poll instead, a keystroke wakes the loop's own thread directly, and the
//! decoded key never crosses a thread at all. The old shape paid two
//! serialized deep-idle wakes per keystroke (kernel to input thread, then
//! input thread to loop); this one pays exactly the first.

#[cfg(not(unix))]
use crate::keys::encode_terminal_key;
#[cfg(not(unix))]
use crate::mouse::encode_mouse;
use crate::terminal::TermSizeCell;
#[cfg(not(unix))]
use crossterm::event::Event;
#[cfg(unix)]
use std::io::IsTerminal;
#[cfg(unix)]
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
#[cfg(unix)]
use std::time::Duration;
// the reader that upgrades a capability is the unix descriptor loop below
#[cfg_attr(not(unix), allow(unused_imports))]
use view_core::model::TermCaps;
#[cfg(not(unix))]
use view_core::msg::Key;
use view_core::msg::Msg;

/// Whether the terminal is lent to another program: a shell the session
/// was suspended to, or a player it handed the screen to.
///
/// Process-wide because the terminal is: both the unix readiness loop and
/// the non-unix reader thread consult it, and the non-unix loop holds no
/// input handle to carry it on.
static LENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Lends the terminal's input (`true`) or takes it back (`false`). While
/// lent, nothing here reads the terminal, and an interrupt or quit signal
/// the borrower's keys raise is swallowed.
///
/// On unix a loan ends through `InputSource::end_loan`, which judges a
/// signal the loan left pending before the terminal is taken back.
pub fn set_lent(lent: bool) {
    LENT.store(lent, std::sync::atomic::Ordering::Relaxed);
}

/// Whether the terminal is lent; see [`set_lent`].
#[must_use]
pub fn is_lent() -> bool {
    LENT.load(std::sync::atomic::Ordering::Relaxed)
}

/// The descriptor terminal input arrives on, mirroring crossterm's own
/// choice (`tty_fd()` in its unix backend) so readiness on this fd always
/// describes the same kernel input queue crossterm's reads consume:
/// stdin when it is a terminal, a process-owned `/dev/tty` otherwise.
#[cfg(unix)]
struct TtyFd(OwnedFd);

#[cfg(unix)]
impl TtyFd {
    fn open() -> std::io::Result<Self> {
        if std::io::stdin().is_terminal() {
            // a duplicate rather than a borrow of fd 0: both descriptors
            // name the same terminal input queue, and owning the duplicate
            // gives the poll set a fd whose lifetime is `self`'s instead of
            // a temporary `Stdin` handle's
            let owned = std::io::stdin().as_fd().try_clone_to_owned()?;
            return Ok(Self(owned));
        }
        let file = std::fs::File::open("/dev/tty")?;
        Ok(Self(file.into()))
    }

    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

/// The erase character of the terminal input arrives on, which nvim
/// reads as Backspace.
#[cfg(unix)]
pub(crate) fn erase_byte() -> Option<u8> {
    let tty = TtyFd::open().ok()?;
    let mode = rustix::termios::tcgetattr(tty.as_fd()).ok()?;
    Some(mode.special_codes[rustix::termios::SpecialCodeIndex::VERASE])
}

/// The device path of this process's terminal, such as `/dev/pts/3`: the
/// first of standard input, output and error that is a terminal. `None`
/// when none is.
#[cfg(unix)]
#[must_use]
pub fn terminal_name() -> Option<std::path::PathBuf> {
    let named = |fd: BorrowedFd<'_>| {
        let name = rustix::termios::ttyname(fd, Vec::new()).ok()?;
        let name: std::ffi::OsString = std::os::unix::ffi::OsStringExt::from_vec(name.into_bytes());
        Some(std::path::PathBuf::from(name))
    };
    named(std::io::stdin().as_fd())
        .or_else(|| named(std::io::stdout().as_fd()))
        .or_else(|| named(std::io::stderr().as_fd()))
}

/// Makes descriptor 0 name this process's terminal when it does not
/// already, reporting whether terminal input has a descriptor to arrive on
/// once this returns.
///
/// `cmd | view -` starts with a pipe on fd 0 and the terminal only on fd 1
/// and fd 2, and two independent readers then have to find the terminal for
/// themselves: this module's [`InputSource`], and crossterm, whose choice
/// is internal and keyed solely off `isatty(0)`. Both fall back to opening
/// `/dev/tty`, and on macOS that descriptor cannot be watched by anything.
/// `poll(2)` answers `POLLNVAL` and a kqueue `EVFILT_READ` registration
/// fails with `EINVAL`, for the very same terminal that answers normally
/// through fd 1. crossterm's event reader is built once per process and
/// cached, so its registration failing there is permanent: the session
/// paints, and not one keystroke ever arrives.
///
/// Putting the terminal on fd 0 removes the fork rather than patching it.
/// Every reader then resolves the one descriptor the shell already opened
/// on the tty device, which every readiness mechanism on every platform can
/// watch, and none of them reaches for `/dev/tty` at all. nvim does the
/// same thing, for the same reason, when its own stdin is a pipe.
///
/// The piped content is not lost to this: `main` duplicates fd 0 for the
/// engine's stdin relay before calling here, and a session that never asked
/// for `-` has no use for those bytes in the first place.
///
/// `/dev/tty` remains the last resort, for a session whose three standard
/// descriptors are all redirected. It is last because it is the one that
/// macOS cannot watch, not because it is least likely.
#[cfg(unix)]
pub fn adopt_terminal_stdin() -> bool {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return true;
    }
    let stdout = std::io::stdout();
    if stdout.is_terminal() && rustix::stdio::dup2_stdin(&stdout).is_ok() {
        return true;
    }
    let stderr = std::io::stderr();
    if stderr.is_terminal() && rustix::stdio::dup2_stdin(&stderr).is_ok() {
        return true;
    }
    // read-write, matching what crossterm's own `/dev/tty` fallback opens:
    // fd 0 is shared with every other reader from here on, and one of them
    // opening the same device with wider access would otherwise be the only
    // difference between two descriptors that must behave identically
    std::fs::File::options()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .is_ok_and(|tty| rustix::stdio::dup2_stdin(&tty).is_ok())
}

/// Standard output pointed at this process's terminal for as long as the
/// value lives, for a report that asks the terminal what it can do while
/// its own output goes to a pipe or a file. Dropping it flushes what was
/// written to the terminal and points descriptor 1 back where it was.
#[cfg(unix)]
pub struct StdoutOnTerminal(Option<OwnedFd>);

#[cfg(unix)]
impl StdoutOnTerminal {
    /// Puts the terminal on descriptor 0 through
    /// [`adopt_terminal_stdin`], then on descriptor 1 when that is not the
    /// terminal already, keeping a copy of what descriptor 1 was. `None`
    /// when this process has no terminal at all.
    ///
    /// # Errors
    ///
    /// Returns the underlying `std::io::Error` when the terminal cannot be
    /// opened or a descriptor cannot be copied.
    pub fn point() -> std::io::Result<Option<Self>> {
        if !adopt_terminal_stdin() {
            return Ok(None);
        }
        if std::io::stdout().is_terminal() {
            return Ok(Some(Self(None)));
        }
        let tty = match std::fs::File::options()
            .read(true)
            .write(true)
            .open("/dev/tty")
        {
            Ok(tty) => OwnedFd::from(tty),
            Err(_) if std::io::stderr().is_terminal() => rustix::io::dup(std::io::stderr())?,
            Err(err) => return Err(err),
        };
        let saved = rustix::io::dup(std::io::stdout())?;
        rustix::stdio::dup2_stdout(&tty)?;
        Ok(Some(Self(Some(saved))))
    }
}

#[cfg(unix)]
impl Drop for StdoutOnTerminal {
    fn drop(&mut self) {
        use std::io::Write;
        // bytes still buffered for the terminal would otherwise reach the
        // pipe once descriptor 1 is pointed back at it
        let _ = std::io::stdout().flush();
        if let Some(saved) = &self.0 {
            let _ = rustix::stdio::dup2_stdout(saved);
        }
    }
}

/// Reads whatever the terminal has ready right now, or `None` when it has
/// nothing (or the read failed).
///
/// The readiness poll is what makes this safe to call on the raw-mode
/// terminal at all: `cfmakeraw` leaves `VMIN=1`, so a read issued against
/// an empty queue blocks until a key is pressed. Asking `poll(2)` with a
/// zero timeout first turns that into "read only what is already there".
#[cfg(unix)]
fn read_ready(fd: BorrowedFd<'_>) -> Option<Vec<u8>> {
    use rustix::event::{PollFd, PollFlags};

    let mut fds = [PollFd::from_borrowed_fd(fd, PollFlags::IN)];
    let ready = matches!(
        rustix::event::poll(&mut fds, Some(&rustix::event::Timespec::default())),
        Ok(n) if n > 0
    );
    if !ready {
        return None;
    }
    let mut buf = [0_u8; 256];
    match rustix::io::read(fd, &mut buf) {
        Ok(0) | Err(_) => None,
        Ok(n) => Some(buf[..n].to_vec()),
    }
}

/// The event mask [`terminal_hungup`] polls with: empty, except on Darwin,
/// where an empty one watches nothing at all.
///
/// `poll(2)` there is a kqueue underneath, registering one filter per
/// asked-for event and none at all for a descriptor whose mask is empty, so
/// the call answers `n=0, revents=0` for a hung-up pty slave and for a
/// closed descriptor alike: neither a hangup nor a `POLLNVAL` could be seen
/// on that platform, and a macOS session read EOF off its gone terminal
/// forever instead of leaving. `POLLIN` is what registers `EVFILT_READ`,
/// whose `EV_EOF` arrives as `POLLHUP`; an unwatchable descriptor then
/// answers `POLLNVAL`, and a live terminal with bytes ready answers
/// `POLLIN` alone, which is none of the three flags read below.
///
/// Linux reports all three whatever the mask holds, so it keeps the empty
/// one and asks the kernel exactly what it asked before. The same arm
/// covers every other non-Apple unix -- FreeBSD, NetBSD, the illumos
/// family -- where POSIX asks for the three regardless of the mask and
/// FreeBSD's `pollscan` ORs `POLLERR|POLLHUP|POLLNVAL` into what it hands
/// `fo_poll`. That is read off the FreeBSD source: Linux and macOS are the
/// only unixes this tree has a host for, so no other one is measured.
#[cfg(target_vendor = "apple")]
const HANGUP_EVENTS: rustix::event::PollFlags = rustix::event::PollFlags::IN;
#[cfg(all(unix, not(target_vendor = "apple")))]
const HANGUP_EVENTS: rustix::event::PollFlags = rustix::event::PollFlags::empty();

/// Whether the terminal has hung up: its far end is gone, and every read on
/// this descriptor from here on answers EOF or `EIO`.
///
/// Asked before crossterm is allowed anywhere near the descriptor, because
/// crossterm cannot answer it. Its unix event source breaks its read loop on
/// `WouldBlock` alone and treats every other outcome -- a zero-length read
/// and an `EIO` alike -- as "no event parsed yet, read again", so a hung-up
/// tty holds it inside `poll` at 100% CPU and it never returns the error
/// that would end the session (crossterm 0.29,
/// `event::source::unix::mio::UnixInternalEventSource::try_read`). That is
/// the whole of this defect: a view whose driver closed the pty master spun
/// for days over every measurement window on this host.
///
/// One zero-timeout `poll(2)` on one descriptor and no read at all:
/// `POLLHUP`, `POLLERR` and `POLLNVAL` are the answer whether or not they
/// were asked for, so the mask ([`HANGUP_EVENTS`]) is the narrowest each
/// kernel accepts and an ordinary readable terminal still leaves all three
/// clear. `POLLNVAL` counts as a hangup too: it is the answer a macOS
/// `/dev/tty` fallback descriptor gives (see [`adopt_terminal_stdin`]), and
/// a descriptor no readiness mechanism can watch has exactly the same
/// consequence as one whose far end is gone.
///
/// Unix only, as the whole descriptor loop around it is. The Windows
/// session reads through crossterm's console backend, which has no
/// descriptor to poll and no `EIO` read to spin on: a closed console ends
/// the process itself.
#[cfg(unix)]
fn terminal_hungup(fd: BorrowedFd<'_>) -> bool {
    use rustix::event::{PollFd, PollFlags};

    let mut fds = [PollFd::from_borrowed_fd(fd, HANGUP_EVENTS)];
    let ready = matches!(
        rustix::event::poll(&mut fds, Some(&rustix::event::Timespec::default())),
        Ok(n) if n > 0
    );
    ready
        && fds[0]
            .revents()
            .intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL)
}

/// One non-blocking drain's outcome, telling the caller whether the
/// terminal side of the poll set is still trustworthy.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainOutcome {
    /// Every ready event was decoded and delivered.
    Drained,
    /// The event source itself failed (the terminal is gone): the caller
    /// must stop polling the terminal fd, or a hung-up descriptor turns
    /// the readiness poll into a busy loop.
    SourceLost,
}

/// Creates a signal self-pipe's two ends with `O_CLOEXEC`/`O_NONBLOCK`
/// already set on both, matching `pipe2`'s atomic guarantee.
#[cfg(all(unix, not(target_vendor = "apple")))]
fn new_signal_pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    Ok(rustix::pipe::pipe_with(
        rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK,
    )?)
}

// macOS has no atomic pipe2-equivalent syscall, so rustix compiles
// `pipe_with`/`PipeFlags` out entirely on apple targets (see rustix's
// `pipe.rs`: both are `#[cfg(not(apple))]`). The fallback below sets the
// same two flags non-atomically, one `fcntl` call per fd, after a plain
// `pipe()`. That gap between creation and flagging is safe here because
// this runs from `InputSource::open`, called synchronously from `main`
// before the engine (and therefore any subprocess) is spawned and before
// any other thread exists -- there is no fork/exec in the program's
// lifetime yet that could inherit these fds un-flagged.
#[cfg(target_vendor = "apple")]
fn new_signal_pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let (read, write) = rustix::pipe::pipe()?;
    set_cloexec_nonblock(&read)?;
    set_cloexec_nonblock(&write)?;
    Ok((read, write))
}

#[cfg(target_vendor = "apple")]
fn set_cloexec_nonblock(fd: &OwnedFd) -> std::io::Result<()> {
    let mut fd_flags = rustix::io::fcntl_getfd(fd)?;
    fd_flags.insert(rustix::io::FdFlags::CLOEXEC);
    rustix::io::fcntl_setfd(fd, fd_flags)?;

    let mut status_flags = rustix::fs::fcntl_getfl(fd)?;
    status_flags.insert(rustix::fs::OFlags::NONBLOCK);
    Ok(rustix::fs::fcntl_setfl(fd, status_flags)?)
}

/// nvim's own default `ttimeoutlen`, held until the engine relays what the
/// user's configuration actually says
/// ([`set_escape_timeout`](InputSource::set_escape_timeout)), so a session
/// that never hears differently waits exactly as long as nvim does before
/// reading a half-arrived key code as the chord its bytes spell.
#[cfg(unix)]
const DEFAULT_ESCAPE_TIMEOUT: Duration = Duration::from_millis(50);

/// The pollable input handle: the terminal read fd plus a SIGWINCH
/// self-pipe, both exposed as borrowed fds for the runtime loop's
/// readiness poll, with all reading and decoding kept behind
/// [`drain`](Self::drain).
///
/// The self-pipe exists because a resize is a signal, not a byte on the
/// tty: a loop sleeping in a raw fd poll would never learn of one until
/// the next keystroke. A crate-owned pipe registered on SIGWINCH gives the
/// loop's poll set a readable fd for exactly that moment; the drain that
/// follows asks the terminal its new size and delivers the message.
///
/// A second self-pipe carries the signals that ask this process to stop.
/// They are folded into the loop rather than left to their default
/// disposition because the default one ends the process where it stands:
/// raw mode on, the alternate screen up, the kitty keyboard protocol still
/// pushed, no destructor and no panic hook run --
/// a terminal the user has to repair from another shell, which over SSH
/// (the link drops, sshd HUPs the session) is the ordinary way to die. A
/// self-pipe is what keeps the handler itself async-signal-safe: it stores
/// the signal number and writes one byte, and every restore runs on the
/// loop thread afterwards.
#[cfg(unix)]
pub struct InputSource {
    tty: TtyFd,
    winch_read: OwnedFd,
    fatal_read: OwnedFd,
    /// The write end the signal handlers were registered on, kept so a
    /// hangup can wake the readiness poll through the same pipe a signal
    /// wakes it through.
    fatal_write: OwnedFd,
    /// The last `SIGHUP` or `SIGTERM`, held apart from `interrupt_signal`
    /// so an interrupt landing after a termination cannot overwrite it.
    fatal_signal: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// The last `SIGINT` or `SIGQUIT`.
    interrupt_signal: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Held for its `Drop`, which unregisters every signal hook this
    /// handle took.
    _hooks: SignalHooks,
    dead: bool,
    /// Armed for [`PROBE_HARD_CAP`](crate::tiers::PROBE_HARD_CAP) after a
    /// startup that wrote the capability probe's queries. See
    /// [`InputSource::open_after_probe`].
    guard: Option<LateReplyGuard>,
    /// What the guard decoded out of a swept read -- keystrokes, and the
    /// capability upgrade a recognized answer resolves to -- waiting for
    /// the next [`drain`](InputSource::drain) to hand them over.
    guard_msgs: std::collections::VecDeque<Msg>,
    /// A sequence whose final byte has not arrived, with the instant its
    /// first byte did.
    pending: Option<(Vec<u8>, std::time::Instant)>,
    /// How long a half-arrived key code may wait for the rest of itself
    /// before it is read as the chord its bytes spell. Zero is what both
    /// of nvim's own sentinels resolve to: read it on the pass that read
    /// the bytes.
    escape_timeout: Duration,
    /// The keys the session registers in nvim, which a kitty report may
    /// reach by its base-layout key.
    registered: Vec<String>,
    /// The capabilities the guard ended on and every answer through tmux
    /// since, where the probe sent queries wrapped. tmux can drop those and
    /// view asks them again, so an answer is taken whenever it comes. See
    /// [`InputSource::open_after_probe`].
    through_tmux: Option<TermCaps>,
    /// Where `pending` is an answer through tmux a read cut behind its
    /// whole head: how many bytes the read that brought the head brought.
    /// Those are the terminal's if the answer never ends, and what came
    /// behind them was typed.
    cut_answer: Option<usize>,
    /// After an answer through tmux was given up on: how many bytes of its
    /// longest length were not dropped with its head, and until when its
    /// end is still dropped where it arrives.
    late_tail: Option<(usize, std::time::Instant)>,
    /// When the terminal answered a status question, until
    /// [`take_status_answer`](Self::take_status_answer) takes it.
    status_answer: Option<std::time::Instant>,
    /// Whether a status question is waiting for its answer, which is the
    /// only time the head of one is waited on past the key timeout.
    status_asked: bool,
}

/// The state behind [`InputSource::open_after_probe`]: how long the terminal is
/// still allowed to answer, the bytes of a reply it has so far only half
/// delivered, and the capabilities its answers have resolved to.
#[cfg(unix)]
struct LateReplyGuard {
    until: std::time::Instant,
    buf: Vec<u8>,
    /// When the last byte was read, which dates a run held for the read
    /// that finishes it.
    last_read: std::time::Instant,
    /// Whether every read since the buffer was last empty brought a single
    /// byte, the shape of keys typed one at a time.
    typed_bytewise: bool,
    /// Whether a sweep found nothing to read after the key timeout had
    /// passed on the held run. A byte is dated at the read that takes it,
    /// and a loop kept off the CPU reads a byte late that arrived in time,
    /// so only an empty sweep shows the next byte arrived late.
    lapsed_idle: bool,
    /// Whether `until` has already been moved past the cap once, to let a
    /// stalled answer's tail arrive and be discarded with it.
    overtime: bool,
    /// Whether the DA1 fence is still owed. Until it arrives every answer
    /// in the batch is expected, so a run that may open one is held to the
    /// cap. Once it has arrived, a run a keyboard can also produce is held
    /// only for nvim's key timeout, the wait the steady-state decoder gives
    /// it.
    fence_owed: bool,
    /// Whether the fence came from a ConPTY, whose terminal answers behind it.
    fence_proxied: bool,
    /// Everything the probe's own window settled on, plus every later
    /// answer folded into it. Held so a sweep can tell a reply that
    /// changes the session's capabilities from one that only restates
    /// them.
    caps: TermCaps,
    /// Whether a cursor-position report still answers the box-glyph
    /// question rather than being a keypress that looks like one.
    ///
    /// Inherited from the probe and cleared for good by the first CPR any
    /// sweep consumes or by the terminal's own fence, behind which no CPR
    /// answer can come, because `scan_replies` starts over on a buffer this
    /// guard drains between sweeps and would otherwise re-ask a question
    /// already answered on every read for the rest of the cap. `\x1b[1;2R`
    /// is tmux's `Shift-F3`; once the answer is in, those six bytes are the
    /// user's.
    cpr_wanted: bool,
    /// The probe's [`pictures_refused`](crate::tiers::ProbeOutcome::pictures_refused),
    /// replaced by the name in an XTVERSION answer any sweep reads.
    pictures_refused: bool,
    /// The probe's [`asked_through_tmux`](crate::tiers::ProbeOutcome::asked_through_tmux).
    asked_through_tmux: bool,
    /// The probe's [`owed_picture`](crate::tiers::ProbeOutcome::owed_picture),
    /// released when the terminal's own fence arrives.
    owed_picture: crate::tiers::OwedPicture,
}

#[cfg(unix)]
impl LateReplyGuard {
    /// The capabilities to go on folding answers through tmux onto once the
    /// guard is over, or `None` where nothing went out wrapped.
    fn through_tmux(&self) -> Option<TermCaps> {
        self.asked_through_tmux.then_some(self.caps)
    }
}

#[cfg(unix)]
impl LateReplyGuard {
    /// When the held run is given up on: the cap while the fence is owed or
    /// was answered by a ConPTY, for a run only the terminal sends, and for
    /// a paste, whose closer no key timeout bounds. Any other run is a
    /// keypress as much as an answer, and behind the terminal's own fence it
    /// waits `escape_timeout` from its last byte, as the steady-state
    /// decoder would make it wait.
    fn held_until(&self, escape_timeout: Duration) -> std::time::Instant {
        if self.fence_owed
            || self.fence_proxied
            || crate::tiers::is_terminal_only_remainder(&self.buf)
            || !crate::keys::forceable(&self.buf)
        {
            return self.until;
        }
        (self.last_read + escape_timeout).min(self.until)
    }
}

/// The signals that must end the session through view's own teardown
/// rather than where they land.
///
/// `SIGINT` and `SIGQUIT` are in the set for signals sent from outside
/// (`kill -INT`, a process-group interrupt): raw mode clears `ISIG`, so a
/// user's own `<C-c>` reaches view as a key and never reaches this path.
/// A program the terminal is lent to keeps `ISIG`, so its `<C-c>` and
/// `<C-\>` reach view's process group as these two signals, and
/// [`InputSource::take_fatal_signal`] swallows them while the terminal is
/// lent.
#[cfg(unix)]
const FATAL_SIGNALS: [std::ffi::c_int; 4] = [
    signal_hook::consts::SIGHUP,
    signal_hook::consts::SIGTERM,
    signal_hook::consts::SIGINT,
    signal_hook::consts::SIGQUIT,
];

/// Whether `signal`, delivered while the terminal is lent, is the
/// borrower's own interrupt or quit.
#[cfg(unix)]
fn swallowed_while_lent(signal: usize) -> bool {
    [signal_hook::consts::SIGINT, signal_hook::consts::SIGQUIT]
        .into_iter()
        .any(|s| usize::try_from(s).is_ok_and(|s| s == signal))
}

/// The signal-hook registrations one [`InputSource`] takes, released when it
/// is dropped.
///
/// Each pipe registration owns a write end until it is unregistered, so a
/// handle that dropped its ids kept a descriptor per registration and a
/// handler per signal for the rest of the process.
#[cfg(unix)]
struct SignalHooks(Vec<signal_hook::SigId>);

#[cfg(unix)]
impl SignalHooks {
    /// Registers the SIGWINCH pipe and the hooks of every signal in
    /// `fatal` ([`FATAL_SIGNALS`] outside tests). A registration that fails
    /// drops the ones already taken with it.
    fn register(
        winch_write: OwnedFd,
        fatal_write: &OwnedFd,
        fatal_signal: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
        interrupt_signal: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
        fatal: &[std::ffi::c_int],
    ) -> std::io::Result<Self> {
        let mut hooks = Self(Vec::new());
        hooks.0.push(signal_hook::low_level::pipe::register(
            signal_hook::consts::SIGWINCH,
            winch_write,
        )?);
        // one signal's hooks run in registration order, so the ones below
        // are ordered by what each of them makes true for the next:
        //
        // 1. the number is recorded first, so a byte on the pipe always
        //    has a signal to read behind it;
        // 2. the shutdown is armed on a flag still false, so it fires on
        //    the *second* delivery only -- a loop too wedged to reach its
        //    own quit stays killable with a repeat `kill`, not just
        //    `SIGKILL`;
        // 3. the flag is raised, arming that second delivery;
        // 4. the byte wakes the readiness poll last of all.
        //
        // that repeat-signal escape hatch is a deliberately blunt one:
        // `_exit` runs from the handler, so a second signal ends the process
        // with raw mode on, the alternate screen up and the kitty keyboard
        // protocol still pushed. It is still the better outcome, because the
        // alternative is an editor that cannot be ended without `SIGKILL`,
        // and a `reset` repairs a terminal where a lost session cannot be
        // recovered. Only `SIGHUP` and `SIGTERM` arm it: a program the
        // terminal is lent to raises `SIGINT` and `SIGQUIT` from its own
        // keys, as often as its user presses them, and the handler cannot
        // tell whether the terminal is lent when one lands.
        let repeat = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        for &signal in fatal {
            // a signal that cannot be recorded is left unregistered rather
            // than recorded as 0, which is `take_fatal_signal`'s "nothing
            // delivered" answer and would spin the readiness poll on a woken
            // fd with no message behind it
            let Ok(recorded) = usize::try_from(signal) else {
                continue;
            };
            let interrupt = swallowed_while_lent(recorded);
            let slot = if interrupt {
                interrupt_signal
            } else {
                fatal_signal
            };
            hooks.0.push(signal_hook::flag::register_usize(
                signal,
                std::sync::Arc::clone(slot),
                recorded,
            )?);
            if !interrupt {
                hooks
                    .0
                    .push(signal_hook::flag::register_conditional_shutdown(
                        signal,
                        128 + signal,
                        std::sync::Arc::clone(&repeat),
                    )?);
                hooks.0.push(signal_hook::flag::register(
                    signal,
                    std::sync::Arc::clone(&repeat),
                )?);
            }
            hooks.0.push(signal_hook::low_level::pipe::register(
                signal,
                fatal_write.try_clone()?,
            )?);
        }
        Ok(hooks)
    }
}

#[cfg(unix)]
impl Drop for SignalHooks {
    fn drop(&mut self) {
        for id in self.0.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

#[cfg(unix)]
impl InputSource {
    /// Opens the handle: resolves the terminal fd and registers the
    /// SIGWINCH and fatal-signal self-pipes.
    ///
    /// # Errors
    ///
    /// Returns the underlying `std::io::Error` if the terminal fd or the
    /// signal pipe cannot be set up.
    pub fn open() -> std::io::Result<Self> {
        Self::open_with(None)
    }

    /// [`open`](Self::open) for a startup handing the terminal over from its
    /// capability probe, with the late-reply guard armed for
    /// [`PROBE_HARD_CAP`](crate::tiers::PROBE_HARD_CAP) unless no query
    /// was written.
    ///
    /// Four things in [`ProbeOutcome`](crate::tiers::ProbeOutcome) concern
    /// the input path, and the whole outcome is taken rather than picked
    /// apart so that a fifth reaches here by existing: `caps` is what the
    /// probe resolved, the floor every later answer is folded onto;
    /// `fence_seen` is whether the DA1 fence arrived; `partial_reply` is
    /// the run the probe's scan stopped on, still a live prefix of some
    /// answer grammar, carried across the handover so the read that brings
    /// its tail completes an answer rather than scanning a headless one;
    /// and `cpr_seen` is the box-glyph question's own bound, without which
    /// the guard re-asks on every sweep a question the probe already had
    /// answered.
    ///
    /// The guard is armed whether or not the fence arrived. A terminal
    /// answers queries in the order it received them and the fence is asked
    /// last, but the fence can be answered by something between view and
    /// the terminal: a Windows ConPTY answers it itself and passes the
    /// keyboard-flags and XTVERSION queries on to the terminal in front of
    /// it, whose answers then arrive behind the fence (capture AA in
    /// `docs/terminal-probe-wire-capture.md`). A reply landing after the
    /// probe has handed the terminal over is not harmless: a DCS answer cut
    /// by a read types its name into the buffer as keys, and an answer read
    /// whole by the key decoder is dropped along with what it said about
    /// the terminal. A guard that idles costs typed bytes one scan.
    ///
    /// While armed, ready bytes are read here first and matched against the
    /// grammars the query batch can be answered with
    /// (`scan_replies`). A run that completes
    /// one is the terminal's: its bytes are kept off the key path, and what
    /// it answered is folded into `settled` and handed to the loop as
    /// [`Msg::CapsAnsweredLate`] whenever
    /// that changes the session's capabilities. This is what lets the probe
    /// stop waiting: the answer it would have blocked the first frame for
    /// arrives here instead, and revises a session that is already
    /// editable. A run that is still a live
    /// prefix of one waits for the read that finishes it, and so does a
    /// keypress whose own sequence is half arrived, whether or not the
    /// terminal put bytes of its own behind it in the same read. The first
    /// byte
    /// that leaves every grammar ends the answer there: everything from
    /// that byte on is the user's and is decoded
    /// (`decode_residue`) into the keys it
    /// is, and where the run in front of it was provably the terminal's --
    /// `ESC [ ?` is a shape no keyboard emits -- that stalled answer is
    /// dropped without taking the keypress with it.
    ///
    /// Only the grammars decide, which is what keeps a keystroke out of the
    /// guard's mouth: `?2026` plus the `c`, `u` or `y` a user pressed while
    /// the terminal stalled is not a DA1 fence, a kitty claim or a DECRPM
    /// answer, and `ESC P` followed by a byte no DCS answer carries is
    /// Alt+Shift+P.
    ///
    /// Recognizing an answer costs a typed byte nothing, so it lasts
    /// [`PROBE_HARD_CAP`](crate::tiers::PROBE_HARD_CAP) from the handover,
    /// fence or no fence. Replies land in whatever read the link happens to
    /// deliver them in, and one that arrives whole, in its own read, after a
    /// keystroke has already come through is the ordinary case on a slow link,
    /// not an exotic one.
    ///
    /// Two shapes are kept back rather than decoded on arrival, both of them
    /// buffer tails with nothing typed behind them to delay: a live answer
    /// prefix, and a keypress whose own sequence is still arriving (`ESC [`,
    /// `ESC O`, a CSI whose final byte has not landed). The read that
    /// finishes either one decodes it -- a split arrow arrives as the arrow
    /// -- and a read that finishes neither drops the introducer alone, so
    /// `ESC [` followed by `hello` costs two bytes and types five keys.
    ///
    /// Nothing of the user's is dropped unseen. When the cap expires,
    /// whatever is still buffered goes to the steady-state decoder, unless
    /// it is provably the terminal's own half-arrived answer. Such an
    /// answer is typed when every read that built it brought one byte, the
    /// shape of keys typed one at a time. Otherwise it is held one key
    /// timeout more, so a tail arriving in that time completes it and is
    /// dropped with it, and the first byte outside it is typed.
    ///
    /// A reply split inside its first bytes (`ESC`, `ESC P`, `ESC P >`) is
    /// held the same way. Those runs are also Escape and Alt chords, so
    /// they wait for the read that decides. While the fence is owed, and
    /// behind a fence a ConPTY answered with its own parameters, that wait
    /// is the cap, unless nvim's key timeout passes with nothing more to
    /// read and the next read does not complete an answer with the run, or
    /// the run and that read each brought one byte. A byte that had already
    /// arrived when the key timeout passed is read with the run, however
    /// late the read that takes it. Behind any other fence the wait is nvim's
    /// key timeout. Either way the run is then typed as the keys it spells.
    ///
    /// The answers to the two graphics queries sent wrapped for tmux are
    /// the exception to the cap: tmux can drop those queries, the terminal
    /// is asked them again, and an answer under either id upgrades the
    /// session whenever it arrives. Past the cap only those two ids are
    /// read as answers. Every other grammar is a keypress again.
    ///
    /// Past the cap an answer is taken between keys, by the key decoder's
    /// own pass, and is pasted text inside a bracketed paste. One a read
    /// cut behind its whole head waits for its end with the bytes behind
    /// it, for one key timeout from the read that brought the head and
    /// while it is no longer than the longest answer runs. Given up on,
    /// what that first read brought of it is dropped, the bytes behind are
    /// read as keys in order, and the end of the answer is dropped where it
    /// still arrives within [`PROBE_HARD_CAP`](crate::tiers::PROBE_HARD_CAP).
    /// A run cut before the head is whole is `ESC _ G` and what a person
    /// typed behind it: it waits as any unfinished key code does and is
    /// then read as the keys it spells.
    ///
    /// A separate constructor rather than a call after `open`, so the
    /// seeded tail is in hand before this handle's first read rather than
    /// one read later.
    ///
    /// # Errors
    ///
    /// Returns the underlying `std::io::Error` if the terminal fd or the
    /// signal pipe cannot be set up.
    pub fn open_after_probe(outcome: &crate::tiers::ProbeOutcome) -> std::io::Result<Self> {
        if outcome.unprobed {
            return Self::open_with(None);
        }
        let now = std::time::Instant::now();
        Self::open_with(Some(LateReplyGuard {
            until: now + crate::tiers::PROBE_HARD_CAP,
            buf: outcome.partial_reply.clone(),
            last_read: now,
            typed_bytewise: outcome.partial_reply.is_empty(),
            lapsed_idle: false,
            overtime: false,
            caps: outcome.caps,
            fence_owed: !outcome.fence_seen,
            fence_proxied: outcome.fence_from_conpty,
            cpr_wanted: !outcome.cpr_seen && !(outcome.fence_seen && !outcome.fence_from_conpty),
            pictures_refused: outcome.pictures_refused,
            asked_through_tmux: outcome.asked_through_tmux,
            owed_picture: outcome.owed_picture.clone(),
        }))
    }

    fn open_with(guard: Option<LateReplyGuard>) -> std::io::Result<Self> {
        let tty = TtyFd::open()?;
        let (winch_read, winch_write) = new_signal_pipe()?;
        let (fatal_read, fatal_write) = new_signal_pipe()?;
        let fatal_signal = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let interrupt_signal = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hooks = SignalHooks::register(
            winch_write,
            &fatal_write,
            &fatal_signal,
            &interrupt_signal,
            &FATAL_SIGNALS,
        )?;
        let mut source = Self {
            tty,
            winch_read,
            fatal_read,
            fatal_write,
            fatal_signal,
            interrupt_signal,
            _hooks: hooks,
            dead: false,
            guard: None,
            guard_msgs: std::collections::VecDeque::new(),
            through_tmux: None,
            cut_answer: None,
            late_tail: None,
            status_answer: None,
            status_asked: false,
            pending: None,
            escape_timeout: DEFAULT_ESCAPE_TIMEOUT,
            registered: Vec::new(),
        };
        if guard.is_some() {
            source.guard = guard;
            source.sweep_late_replies();
        }
        Ok(source)
    }

    /// Whether this handle is still holding the terminal's bytes back for
    /// an answer the startup probe did not get.
    ///
    /// False is the steady state and the state of every session whose
    /// terminal answered its fence in time. It is also the only way to
    /// observe the guard from outside: every other difference it makes is
    /// a reply that never reached the key path.
    #[must_use]
    pub fn still_listening(&self) -> bool {
        self.guard.is_some()
    }

    /// Reads whatever the terminal still owes the capability probe,
    /// keeping its bytes off the key path and its answer as a capability
    /// revision. A no-op unless armed, which is the
    /// whole cost on every session whose terminal answered the fence.
    fn sweep_late_replies(&mut self) {
        let Some(mut guard) = self.guard.take() else {
            return;
        };
        let now = std::time::Instant::now();
        if now >= guard.until {
            self.through_tmux = guard.through_tmux();
            // out of time is not proof of anything about bytes that could
            // still be a keypress, so those go on to the steady-state
            // decoder, dated from their last byte, which also keeps a paste
            // still arriving whole. A terminal-only run typed one byte per
            // read is a person's keys too. What is provably the terminal's
            // own half-arrived answer gets one key timeout more, so a tail
            // still on its way completes the answer and dies with it; a
            // tail later than that is typed, as the steady decoder types it
            if guard.buf.is_empty() {
                return;
            }
            if !crate::tiers::is_terminal_only_remainder(&guard.buf) {
                self.pending = Some((guard.buf, guard.last_read));
                return;
            }
            if guard.typed_bytewise {
                self.queue_residue(&guard.buf);
                return;
            }
            if guard.overtime {
                return;
            }
            guard.overtime = true;
            guard.until = now + self.escape_timeout;
        }
        if guard.buf.is_empty() {
            guard.typed_bytewise = true;
        }
        // a held run the key timeout lapsed on before the next byte arrived
        // is what the steady decoder would already have typed. Typed one
        // byte per read and followed by one more byte, it is typed now,
        // before that byte can extend it into an answer prefix. Otherwise it
        // is typed after the scan, unless the new bytes complete an answer
        // with it. A byte read late with no empty sweep before it may have
        // arrived in time, so it is scanned with the run, as the steady
        // decoder scans it
        let mut lapsed = 0;
        let mut read_any = false;
        while let Some(chunk) = read_ready(self.tty.as_fd()) {
            if !guard.buf.is_empty() && guard.lapsed_idle {
                if guard.typed_bytewise && chunk.len() == 1 {
                    let held = std::mem::take(&mut guard.buf);
                    self.queue_residue(&held);
                } else if lapsed == 0 {
                    lapsed = guard.buf.len();
                }
            }
            read_any = true;
            guard.lapsed_idle = false;
            guard.typed_bytewise &= chunk.len() == 1;
            guard.buf.extend_from_slice(&chunk);
            guard.last_read = std::time::Instant::now();
        }
        if !read_any && !guard.buf.is_empty() {
            guard.lapsed_idle |= std::time::Instant::now() >= guard.last_read + self.escape_timeout;
        }
        let mut replies = crate::tiers::scan_replies(&guard.buf, guard.cpr_wanted);
        // a question answered stays answered, whichever sweep answered it:
        // the buffer is drained below, so nothing else remembers
        guard.cpr_wanted &= replies.unicode_boxes.is_none() && !replies.all_answered();
        // the same for the terminal's name: a later sweep's graphics `OK`
        // is decided by the name an earlier one read
        guard.pictures_refused = replies.pictures_refused(guard.pictures_refused);
        // the answer's payload, not only its bytes: this is the whole
        // reason the probe may hand the terminal over before the fence --
        // what it would have waited for is recognized here instead, and
        // reaches the loop as the one message that revises the tier
        let upgraded = replies.upgraded(guard.caps, guard.pictures_refused);
        if upgraded != guard.caps {
            guard.caps = upgraded;
            self.guard_msgs.push_back(Msg::CapsAnsweredLate(upgraded));
        }
        if lapsed > 0
            && replies.residue.starts_with(&guard.buf[..lapsed])
            && crate::keys::forceable(&guard.buf[..lapsed])
        {
            self.queue_residue(&guard.buf[..lapsed]);
            replies.residue.drain(..lapsed);
        }
        let typed = crate::keys::decode_residue(&replies.residue, &self.registered);
        // a keypress whose own sequence is still arriving waits for the
        // read that finishes it, exactly as a half-arrived answer does:
        // decoded now it would be dropped down to its `ESC [`, and its tail
        // would reach the next read alone and type an arrow's `A` into the
        // buffer as a literal key. It is put back in front of whatever the
        // scan held on to rather than rewound over, because an answer
        // between the two is consumed here and must not be scanned twice
        let held = replies
            .residue
            .split_off(replies.residue.len() - typed.unfinished);
        guard.buf.drain(..replies.consumed);
        guard.buf.splice(..0, held);
        self.guard_msgs.extend(typed.msgs);
        if replies.all_answered() {
            guard.owed_picture.release();
        }
        // the terminal answers in the order it was asked, so a DA1 behind
        // the probe's own fence answers a status question
        if replies.da1 && !guard.fence_owed {
            self.status_answer.get_or_insert(guard.last_read);
        }
        guard.fence_owed &= !replies.da1;
        guard.fence_proxied |= replies.da1_conpty;
        let due = guard.held_until(self.escape_timeout);
        if due < guard.until && std::time::Instant::now() >= due {
            let held = std::mem::take(&mut guard.buf);
            self.queue_residue(&held);
        }
        self.guard = Some(guard);
    }

    /// Queues `bytes` as the messages they decode to, an escape run still
    /// arriving read as the chord its bytes spell, the way the steady-state
    /// decoder reads one whose key timeout has passed.
    fn queue_residue(&mut self, bytes: &[u8]) {
        self.guard_msgs
            .extend(crate::keys::decode_residue_forced(bytes, &self.registered));
    }

    /// When the terminal answered the status question
    /// [`Term`](crate::terminal::Term) sends behind a live picture, if it
    /// has since the last call. The answer itself reaches no key.
    pub fn take_status_answer(&mut self) -> Option<std::time::Instant> {
        self.status_answer.take()
    }

    /// Tells the source whether a status question is waiting for its
    /// answer. Bytes that open such an answer are held for the rest of it
    /// only while one is, so the same bytes typed by a person are read at
    /// the key timeout.
    pub fn expect_status_answer(&mut self, asked: bool) {
        self.status_asked = asked;
    }

    /// The terminal read fd, for readiness polling only.
    #[must_use]
    pub fn tty_fd(&self) -> BorrowedFd<'_> {
        self.tty.as_fd()
    }

    /// The SIGWINCH self-pipe's read end, for readiness polling only.
    #[must_use]
    pub fn winch_fd(&self) -> BorrowedFd<'_> {
        self.winch_read.as_fd()
    }

    /// The fatal-signal self-pipe's read end, for readiness polling only.
    ///
    /// Stays in the poll set even after the terminal is marked dead: the
    /// terminal going away is exactly when a `SIGHUP` is most likely, and a
    /// session that dropped this fd then would be one no signal could end
    /// through its own teardown.
    #[must_use]
    pub fn fatal_fd(&self) -> BorrowedFd<'_> {
        self.fatal_read.as_fd()
    }

    /// The signal that asked this process to stop, if one has been
    /// delivered since the last call; clears the record and drains the
    /// self-pipe, so a second call reports only a genuinely new signal.
    ///
    /// The number is read before the pipe is drained, and that is also why
    /// the drain is skipped when there is no number: the handlers store it
    /// before they write the byte ([`open`](Self::open)), so a pipe holding
    /// a byte always has a number behind it and the steady state -- every
    /// wakeup of every session that is never signalled -- costs two atomic
    /// swaps and no syscall at all.
    ///
    /// A `SIGHUP` or `SIGTERM` outranks a `SIGINT` or `SIGQUIT` taken in the
    /// same call, whichever arrived first. A `SIGINT` or `SIGQUIT` delivered
    /// while the terminal is lent ([`set_lent`]) is the borrower's own
    /// `<C-c>` or `<C-\>`, and is swallowed.
    pub fn take_fatal_signal(&mut self) -> Option<std::ffi::c_int> {
        use std::sync::atomic::Ordering;

        let terminating = self.fatal_signal.swap(0, Ordering::AcqRel);
        let interrupt = self.interrupt_signal.swap(0, Ordering::AcqRel);
        if terminating == 0 && interrupt == 0 {
            return None;
        }
        let mut scratch = [0_u8; 64];
        while matches!(rustix::io::read(&self.fatal_read, &mut scratch), Ok(n) if n > 0) {}
        let signal = match terminating {
            0 if is_lent() => return None,
            0 => interrupt,
            terminating => terminating,
        };
        std::ffi::c_int::try_from(signal).ok()
    }

    /// Takes the terminal's input back from a loan ([`set_lent`]).
    ///
    /// A signal delivered during the loan is judged while the terminal is
    /// still lent: the borrower's interrupt or quit is swallowed, and a
    /// hangup or termination stays recorded, its byte back on the pipe, for
    /// the next [`take_fatal_signal`](Self::take_fatal_signal).
    pub fn end_loan(&mut self) {
        use std::sync::atomic::Ordering;

        if let Some(kept) = self
            .take_fatal_signal()
            .and_then(|signal| usize::try_from(signal).ok())
        {
            if self
                .fatal_signal
                .compare_exchange(0, kept, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                let _ = rustix::io::write(&self.fatal_write, &[1_u8]);
            }
        }
        set_lent(false);
    }

    /// Whether a prior drain reported the terminal gone; the poll loop
    /// consults this to leave the terminal fd out of its set.
    #[must_use]
    pub fn is_dead(&self) -> bool {
        self.dead
    }

    /// Records the terminal as gone without a drain having said so, for the
    /// caller that learns it from the readiness side instead.
    ///
    /// The case that needs it is a descriptor the readiness mechanism
    /// refuses outright rather than one that hung up: `POLLNVAL` is
    /// level-triggered and returns instantly forever, so a fd that reports
    /// it has to leave the poll set on the spot or the runtime loop spins at
    /// full speed on a terminal it can never read.
    pub fn mark_lost(&mut self) {
        self.dead = true;
    }

    /// Records a hung-up terminal and asks the session to end the way a
    /// `SIGHUP` ends it.
    ///
    /// A closed pty master delivers no signal at all unless the process on
    /// the far side was the session leader, so a driver that never called
    /// `setsid` takes its editor's terminal away and leaves nothing behind
    /// but a descriptor that never sleeps again. Routing it into the
    /// fatal-signal record, byte and all, is what gives that the one
    /// teardown every other exit takes: raw mode restored, the alternate
    /// screen taken down, the children stopped, and the `129` a shell reads
    /// for a hangup as the exit status.
    fn note_hangup(&mut self) {
        self.dead = true;
        self.record_fatal(signal_hook::consts::SIGHUP);
    }

    /// Records `signal` and writes its byte to the fatal-signal pipe,
    /// unless a signal is already recorded: that one has its own byte on
    /// the pipe and its own exit status.
    fn record_fatal(&self, signal: std::ffi::c_int) {
        use std::sync::atomic::Ordering;

        let Ok(recorded) = usize::try_from(signal) else {
            return;
        };
        if self
            .fatal_signal
            .compare_exchange(0, recorded, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let _ = rustix::io::write(&self.fatal_write, &[1_u8]);
        }
    }

    /// Records `signal` as delivered, as its handler would, without sending
    /// it to the process, where every other test in the binary would see
    /// it too.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn probe_fatal_signal(&self, signal: std::ffi::c_int) {
        self.record_fatal(signal);
    }

    /// Whether a message is already decodable right now, without waiting
    /// for the terminal fd to become readable again.
    ///
    /// The one thing that can be: what the late-reply guard's own sweep
    /// pulled off the fd and decoded ahead of this call. Nothing else is
    /// held in userspace -- every byte this handle reads is decoded in the
    /// same call that reads it, so the descriptor's own readiness describes
    /// the whole of the terminal's state and the loop can sleep on it.
    ///
    /// A sequence whose final byte has not arrived is the exception that
    /// proves it: those bytes wait here, but what they are waiting for is a
    /// read or a deadline ([`next_deadline`](Self::next_deadline)), not a
    /// caller to come and collect them.
    ///
    /// False while the terminal is lent ([`set_lent`]).
    pub fn has_buffered(&mut self) -> bool {
        if !self.dead && !is_lent() && terminal_hungup(self.tty.as_fd()) {
            self.note_hangup();
            return false;
        }
        self.has_decoded()
    }

    /// [`has_buffered`](Self::has_buffered) without its hang-up check, for
    /// a caller about to poll the terminal's descriptor, which reports a
    /// hang-up as readable and so leads to the drain that records it.
    pub fn has_decoded(&mut self) -> bool {
        if self.dead || is_lent() {
            return false;
        }
        self.sweep_late_replies();
        !self.guard_msgs.is_empty()
    }

    /// Sets how long a half-arrived key code may wait for the rest of
    /// itself: nvim's own effective `ttimeoutlen`, relayed from the engine.
    ///
    /// The value is the user's rather than view's because the decision it
    /// makes is one nvim would otherwise be making: with view reading the
    /// terminal's bytes itself, a `ttimeoutlen` the user tuned for a slow
    /// link would have stopped applying to the very sequences it was tuned
    /// for. `ttimeout` off and a negative `ttimeoutlen` both arrive here as
    /// zero, which is the engine's own reading of them.
    pub fn set_escape_timeout(&mut self, within: Duration) {
        self.escape_timeout = within;
        // a lapse seen under the old timeout may not have happened under
        // this one; the next empty sweep finds it again if it has
        if let Some(guard) = &mut self.guard {
            guard.lapsed_idle = false;
        }
    }

    /// Replaces the keys the session registers in nvim, as
    /// [`crate::keys::registered_keys`] writes them, which the decode reads
    /// every kitty report against from the next read on.
    pub fn set_registered_keys(&mut self, keys: Vec<String>) {
        self.registered = keys;
    }

    /// When a half-arrived key code must be read as the chord its bytes
    /// spell, so the runtime loop can bound its sleep on it; `None` while
    /// nothing is waiting, or while what is waiting is a paste no keystroke
    /// timeout bounds. A run the late-reply guard holds is due at the
    /// guard's cap while the fence is owed or the run can only be the
    /// terminal's, and otherwise at nvim's key timeout from its last byte.
    /// Held to the cap, it is also due at the key timeout after each read
    /// that leaves it held, when a drain tells a next byte that arrived late
    /// from one read late.
    ///
    /// A deadline in the past is a flush the next
    /// [`drain`](Self::drain) performs, so a caller that turns this into a
    /// sleep saturates rather than waiting a whole clock's wrap.
    ///
    /// `None` while the terminal is lent ([`set_lent`]).
    #[must_use]
    pub fn next_deadline(&self) -> Option<std::time::Instant> {
        if is_lent() {
            return None;
        }
        // the guard also wakes when the key timeout passes on the read that
        // left its run held, so a sweep can see whether the next byte has
        // arrived by then
        let held = self
            .guard
            .as_ref()
            .filter(|guard| !guard.buf.is_empty())
            .into_iter()
            .flat_map(|guard| {
                let lapse = (!guard.lapsed_idle).then(|| guard.last_read + self.escape_timeout);
                std::iter::once(guard.held_until(self.escape_timeout)).chain(lapse)
            });
        escape_deadline(
            self.pending.as_ref(),
            self.escape_timeout,
            self.status_asked,
        )
        .into_iter()
        .chain(held)
        .min()
    }

    /// Drains everything ready without blocking: empties the SIGWINCH
    /// self-pipe, then reads whatever the terminal has and decodes it into
    /// core [`Msg`]s handed to `sink`, publishing any resize to `size`
    /// before its message is delivered -- the same publish-before-queue
    /// ordering the input thread kept, so no frame paints at a shape the
    /// terminal has left.
    ///
    /// Events with no nvim equivalent (key releases, keys with no
    /// notation) are dropped here, exactly as the input thread dropped
    /// them.
    ///
    /// A terminal that has *hung up* is the one case that ends more than
    /// input: there is nothing left to paint to and nothing left to read, so
    /// it is reported through `note_hangup` and the
    /// session leaves by the fatal-signal path.
    ///
    /// Reads nothing while the terminal is lent ([`set_lent`]): its bytes
    /// are the borrower's.
    pub fn drain(&mut self, size: &TermSizeCell, mut sink: impl FnMut(Msg)) -> DrainOutcome {
        if is_lent() {
            return DrainOutcome::Drained;
        }
        if !self.dead && terminal_hungup(self.tty.as_fd()) {
            self.note_hangup();
            return DrainOutcome::SourceLost;
        }
        let mut scratch = [0_u8; 64];
        let mut resized = false;
        while matches!(rustix::io::read(&self.winch_read, &mut scratch), Ok(n) if n > 0) {
            resized = true;
        }
        self.sweep_late_replies();
        for msg in std::mem::take(&mut self.guard_msgs) {
            emit(msg, &mut sink);
        }
        // a resize is the one thing the guard used to hand the fd back
        // for. It arrives as a signal, and its new shape is a TIOCGWINSZ
        // away on the fd this already holds, so the frame is corrected here
        // without the read that would cost the guard a reply. The ioctl is
        // issued directly rather than through `crossterm::terminal::size`,
        // which re-opens `/dev/tty` per call and, when that and stdout both
        // refuse the ioctl, shells out to `tput` -- a subprocess spawn
        // inside the first-paint window. A shape this cannot read, or one
        // the kernel reports as zero because it does not know it yet, is
        // corrected by the next resize rather than lost for good
        if resized {
            if let Ok(shape) = rustix::termios::tcgetwinsize(self.tty_fd()) {
                let (width, height) = (shape.ws_col, shape.ws_row);
                if width > 0 && height > 0 {
                    size.publish(width, height);
                    sink(Msg::Resized { width, height });
                }
            }
        }
        // while the guard is armed the fd is the sweep's alone: a read here
        // would take the byte that finishes an answer and decode it as the
        // keys it is not
        if self.guard.is_none() {
            self.read_and_decode(&mut sink);
        }
        DrainOutcome::Drained
    }

    /// Reads every byte the terminal has ready and hands `sink` what they
    /// decode to, keeping a sequence whose final byte has not arrived for
    /// the read that brings it.
    ///
    /// The kept bytes are prepended to the next read rather than decoded
    /// twice, so an arrow split across two reads arrives as the arrow. What
    /// bounds that wait is nvim's own `ttimeoutlen`
    /// ([`set_escape_timeout`](Self::set_escape_timeout)): once it has
    /// passed, a run still waiting for its final byte is read as the Alt
    /// chord its bytes spell -- `<M-[>` for a bare `ESC [`, `<Esc>` for an
    /// Escape with nothing behind it -- which is termkey's own reading of
    /// the same bytes, and the reading under which either ever reaches the
    /// buffer at all.
    ///
    /// An answer through tmux that a read cut is kept the same way, on the
    /// terms [`open_after_probe`](Self::open_after_probe) states.
    fn read_and_decode(&mut self, sink: &mut impl FnMut(Msg)) {
        let (mut buf, since) = match self.pending.take() {
            Some((bytes, since)) => (bytes, Some(since)),
            None => (Vec::new(), None),
        };
        let cut = self.cut_answer.take();
        let fresh = buf.len();
        let mut arrived = false;
        while let Some(chunk) = read_ready(self.tty.as_fd()) {
            #[cfg(all(unix, feature = "bench-taps"))]
            crate::tap::tap(crate::tap::TAG_BYTES_READ);
            arrived = true;
            buf.extend_from_slice(&chunk);
        }
        if buf.is_empty() {
            return;
        }
        self.drop_late_tail(&mut buf, fresh);
        // a key code left unfinished is dated from the read that delivered
        // a byte, not from the one the run opened with: the engine re-arms
        // its escape timer on every read that leaves a sequence unfinished
        // (`tui/input.c`), so a sequence trickling in a byte at a time gets
        // the whole wait again for each of them. A pass that read nothing
        // is the timer itself coming due, and keeps the instant it is being
        // measured against
        let mut key_since = since.filter(|_| !arrived && cut.is_none());
        let mut cut = cut.zip(since);
        loop {
            let decoded = match &mut self.through_tmux {
                Some(caps) => {
                    crate::keys::decode_residue_through_tmux(&buf, &self.registered, caps)
                }
                None => crate::keys::decode_residue(&buf, &self.registered),
            };
            let still_cut = cut.take().filter(|_| decoded.unfinished == buf.len());
            if decoded.status_answered {
                self.status_answer
                    .get_or_insert_with(std::time::Instant::now);
            }
            let tail = buf.split_off(buf.len() - decoded.unfinished);
            for msg in decoded.msgs {
                emit(msg, sink);
            }
            if tail.is_empty() {
                return;
            }
            let now = std::time::Instant::now();
            if decoded.cut_answer != Some(true) {
                return self.hold_key_code(tail, key_since.take().unwrap_or(now), sink);
            }
            // dated from the read that brought the head and never again:
            // the keys typed behind half an answer wait with it, and for no
            // longer than a key code waits for its own end
            let (brought, opened) = still_cut.unwrap_or((tail.len(), now));
            if now < opened + self.escape_timeout && tail.len() < crate::tiers::TMUX_ANSWER_MAX {
                self.pending = Some((tail, opened));
                self.cut_answer = Some(brought);
                return;
            }
            // given up on: what its first read brought is the terminal's,
            // up to the longest an answer runs, and the rest was typed
            let dropped = brought.min(crate::tiers::TMUX_ANSWER_MAX);
            self.late_tail = Some((
                crate::tiers::TMUX_ANSWER_MAX - dropped,
                now + crate::tiers::PROBE_HARD_CAP,
            ));
            buf = tail;
            buf.drain(..dropped);
        }
    }

    /// Holds `tail`, a key code whose final byte has not arrived, for the
    /// read that brings it, or reads it as the chord its bytes spell once
    /// the key timeout has passed since `opened`.
    fn hold_key_code(
        &mut self,
        tail: Vec<u8>,
        opened: std::time::Instant,
        sink: &mut impl FnMut(Msg),
    ) {
        if opened + held_for(&tail, self.escape_timeout, self.status_asked)
            <= std::time::Instant::now()
            && crate::keys::forceable(&tail)
        {
            for msg in crate::keys::decode_residue_forced(&tail, &self.registered) {
                emit(msg, sink);
            }
            return;
        }
        self.pending = Some((tail, opened));
    }

    /// Drops the end of an answer through tmux whose head was given up on,
    /// where it arrives in the bytes of `buf` from `fresh` on: everything
    /// up to its string terminator, within what is left of an answer's
    /// longest length. Typed as keys it would run as commands.
    fn drop_late_tail(&mut self, buf: &mut Vec<u8>, fresh: usize) {
        let Some((left, until)) = self.late_tail else {
            return;
        };
        if std::time::Instant::now() > until {
            self.late_tail = None;
            return;
        }
        let read = &buf[fresh..];
        let end = read[..read.len().min(left)]
            .windows(2)
            .position(|pair| pair == b"\x1b\\");
        if let Some(end) = end {
            buf.drain(fresh..fresh + end + 2);
            self.late_tail = None;
        }
    }
}

/// Hands one decoded message to the runtime loop, marking a key as the
/// first instant view owns that keystroke.
///
/// The tap fires per delivered key rather than per read: the gated
/// input-path interval closes on the RPC the key turns into, so a tap for a
/// byte run that decodes to no key at all would pair with the next
/// keystroke's RPC and report an interval spanning two keys.
#[cfg(unix)]
fn emit(msg: Msg, sink: &mut impl FnMut(Msg)) {
    #[cfg(all(unix, feature = "bench-taps"))]
    if matches!(msg, Msg::Key(_)) {
        crate::tap::tap(crate::tap::TAG_KEY_READ);
    }
    sink(msg);
}

/// When the bytes held from an unfinished read must be given up on, given
/// the wait in force: [`InputSource::next_deadline`]'s whole decision, as a
/// function of the two values it reads, because the source itself can only
/// be built on a real terminal.
#[cfg(unix)]
fn escape_deadline(
    pending: Option<&(Vec<u8>, std::time::Instant)>,
    within: Duration,
    asked: bool,
) -> Option<std::time::Instant> {
    let (bytes, since) = pending?;
    crate::keys::forceable(bytes).then(|| *since + held_for(bytes, within, asked))
}

/// How long the unfinished run `bytes` waits for the rest of itself: a key
/// code `within` the key timeout, and the head of a status answer as long
/// as the probe's own late answers are waited for while a question is
/// `asked`, since a slow link can cut that answer between two reads.
#[cfg(unix)]
fn held_for(bytes: &[u8], within: Duration, asked: bool) -> Duration {
    if asked && status_answer_head(bytes) {
        within.max(crate::tiers::PROBE_HARD_CAP)
    } else {
        within
    }
}

/// Whether `bytes` opens an answer to the status question and no key code.
#[cfg(unix)]
fn status_answer_head(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x1b[?") && crate::tiers::is_terminal_only_remainder(bytes)
}

/// Translates one crossterm event into the core [`Msg`] the runtime loop
/// dispatches, or `None` for events with no nvim equivalent.
///
/// The non-unix input thread's own translation. On unix the terminal's
/// bytes are decoded here rather than by crossterm's parser
/// ([`crate::keys::decode_residue`]), because that parser folds a doubled
/// `ESC` into one Escape key and holds a bare `ESC [` for a final byte no
/// timeout of its own ever gives up on -- neither of which is what nvim
/// does with the same bytes, and view's whole contract is that a key means
/// there what it means in nvim.
#[cfg(not(unix))]
pub(crate) fn event_to_msg(event: Event, size: &TermSizeCell) -> Option<Msg> {
    match event {
        Event::Key(k) => {
            let kitty = crate::terminal::kitty_keyboard_pushed();
            let named = (!kitty)
                .then(|| crate::keys::console_key(&k, crate::fkeys::installed()))
                .flatten();
            named
                .unwrap_or_else(|| encode_terminal_key(&k, kitty))
                .map(|notation| Msg::Key(Key { notation }))
        }
        Event::Resize(width, height) => {
            // published before the message is queued: the message may sit
            // behind a burst of keys or redraw tokens, and every frame
            // painted in the meantime would otherwise address the
            // terminal's previous shape
            size.publish(width, height);
            Some(Msg::Resized { width, height })
        }
        Event::Paste(text) => Some(Msg::Paste(text)),
        Event::Mouse(m) => Some(Msg::Mouse(encode_mouse(&m))),
        Event::FocusGained => Some(Msg::FocusGained),
        Event::FocusLost => Some(Msg::FocusLost),
    }
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    /// Held by every test here that registers `SIGUSR1` or `SIGUSR2`: a
    /// signal one of them raises reaches every hook registered at that
    /// moment, and would write a byte into another test's pipe.
    static SIGNAL_HOOKS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Dropping the hooks unregisters every one of them: the flags they
    /// set are back to this test's own reference, and both pipes read end
    /// of file, which a pipe does only once every write end a registration
    /// held is closed. `SIGUSR1` and `SIGUSR2` stand in for the fatal set,
    /// whose own members would leave this binary's `SIGINT` and `SIGTERM`
    /// handled by nothing once the hooks are gone.
    #[test]
    fn dropping_the_signal_hooks_releases_every_registration_and_descriptor() {
        use std::sync::{atomic::AtomicUsize, Arc};
        let _hooks = SIGNAL_HOOKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (winch_read, winch_write) = new_signal_pipe().unwrap();
        let (fatal_read, fatal_write) = new_signal_pipe().unwrap();
        let fatal = Arc::new(AtomicUsize::new(0));
        let interrupt = Arc::new(AtomicUsize::new(0));
        let hooks = SignalHooks::register(
            winch_write,
            &fatal_write,
            &fatal,
            &interrupt,
            &[signal_hook::consts::SIGUSR1, signal_hook::consts::SIGUSR2],
        )
        .unwrap();
        assert_eq!(Arc::strong_count(&fatal), 3, "one per registered signal");
        drop(hooks);
        drop(fatal_write);
        assert_eq!(
            Arc::strong_count(&fatal),
            1,
            "a flag hook outlived the drop"
        );
        assert_eq!(Arc::strong_count(&interrupt), 1);
        let mut byte = [0_u8; 1];
        for (name, read) in [("SIGWINCH", &winch_read), ("fatal", &fatal_read)] {
            wait_readable(read.as_fd());
            assert_eq!(
                rustix::io::read(read, &mut byte),
                Ok(0),
                "a {name} pipe registration still holds its write end"
            );
        }
    }

    /// Blocks until `read` is readable, for up to the host deadline: a byte
    /// has arrived, or every write end is closed.
    ///
    /// Other tests in this binary start children, and a child forked while
    /// a write end is open holds its own copy until it execs, or until it
    /// exits where the end is not yet close-on-exec (macOS sets the flag
    /// after the pipe is made). An end this test closed can stay open in
    /// that child for a moment after.
    fn wait_readable(read: BorrowedFd<'_>) {
        let budget = view_test_support::host_deadline(Duration::from_secs(2));
        let timeout = rustix::event::Timespec {
            tv_sec: i64::try_from(budget.as_secs()).unwrap(),
            tv_nsec: i64::from(budget.subsec_nanos()),
        };
        let mut fds = [rustix::event::PollFd::from_borrowed_fd(
            read,
            rustix::event::PollFlags::IN,
        )];
        let _ = rustix::event::poll(&mut fds, Some(&timeout));
    }

    /// A registration that fails partway releases the ones taken before it:
    /// signal 9999 exists nowhere, so its first hook is refused after
    /// `SIGUSR1`'s four are in.
    #[test]
    fn a_registration_refused_partway_releases_the_hooks_before_it() {
        use std::sync::{atomic::AtomicUsize, Arc};
        let _hooks = SIGNAL_HOOKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (winch_read, winch_write) = new_signal_pipe().unwrap();
        let (fatal_read, fatal_write) = new_signal_pipe().unwrap();
        let fatal = Arc::new(AtomicUsize::new(0));
        let interrupt = Arc::new(AtomicUsize::new(0));
        let refused = SignalHooks::register(
            winch_write,
            &fatal_write,
            &fatal,
            &interrupt,
            &[signal_hook::consts::SIGUSR1, 9999],
        );
        assert!(refused.is_err(), "signal 9999 was accepted");
        drop(fatal_write);
        assert_eq!(
            Arc::strong_count(&fatal),
            1,
            "a flag hook outlived the refusal"
        );
        let mut byte = [0_u8; 1];
        for (name, read) in [("SIGWINCH", &winch_read), ("fatal", &fatal_read)] {
            wait_readable(read.as_fd());
            assert_eq!(
                rustix::io::read(read, &mut byte),
                Ok(0),
                "a {name} pipe registration outlived the refusal"
            );
        }
    }

    /// Hooks registered after an earlier set was dropped receive the
    /// signal, and the dropped set's flag does not: a reopened handle wakes
    /// on its own pipe, and nothing of the handle before it still runs.
    #[test]
    fn hooks_registered_after_a_drop_receive_the_signal_alone() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let _hooks = SIGNAL_HOOKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let usr1 = signal_hook::consts::SIGUSR1;
        let register = || {
            let (_, winch_write) = new_signal_pipe().unwrap();
            let (fatal_read, fatal_write) = new_signal_pipe().unwrap();
            let fatal = Arc::new(AtomicUsize::new(0));
            let interrupt = Arc::new(AtomicUsize::new(0));
            let hooks =
                SignalHooks::register(winch_write, &fatal_write, &fatal, &interrupt, &[usr1])
                    .unwrap();
            (hooks, fatal_read, fatal)
        };
        let (first, first_read, first_flag) = register();
        drop(first);
        let (second, second_read, second_flag) = register();
        rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::USR1)
            .unwrap();
        wait_readable(second_read.as_fd());
        let mut byte = [0_u8; 1];
        assert_eq!(
            rustix::io::read(&second_read, &mut byte),
            Ok(1),
            "the second set's pipe saw no signal"
        );
        assert_eq!(
            second_flag.load(Ordering::SeqCst),
            usize::try_from(usr1).unwrap(),
            "the second set's flag saw no signal"
        );
        assert_eq!(
            first_flag.load(Ordering::SeqCst),
            0,
            "a dropped set's flag still ran"
        );
        assert_ne!(
            rustix::io::read(&first_read, &mut byte),
            Ok(1),
            "a dropped set's pipe still received a byte"
        );
        drop(second);
    }

    /// One decoder, in the guard's window and out of it: a second reader
    /// of the same fd is what folded a doubled `ESC` into one Escape key
    /// and held a bare `ESC [` forever, and either is back the moment a
    /// call site here reaches for crossterm's parser again.
    #[test]
    fn nothing_on_the_unix_path_reads_the_terminal_through_crossterm() {
        let source = include_str!("input.rs");
        let reads = [
            concat!("crossterm::event::", "poll("),
            concat!("crossterm::event::", "read("),
        ];
        for (at, line) in source.lines().enumerate() {
            // prose may name the parser this stopped using; code may not
            if line.trim_start().starts_with("//") {
                continue;
            }
            for read in reads {
                assert!(
                    !line.contains(read),
                    "line {} reads the terminal through crossterm: its parser \
                     answers `ESC ESC` with one `<Esc>` and waits on `ESC [` \
                     with no timeout of its own, so a byte it sees is a byte \
                     nvim's own timing no longer decides",
                    at + 1
                );
            }
        }
        // the translation the non-unix thread still needs is fenced off
        // this platform rather than left compiled and unreachable
        assert!(
            source.contains(concat!("#[cfg(not(unix))]\n", "pub(crate) fn event_to_msg")),
            "`event_to_msg` is reachable on unix again, which is a second \
             reading of the same bytes"
        );
    }

    /// The Darwin arm of the mask is invisible to every check this host
    /// runs: the test below passes on Linux with that arm reverted, because
    /// the empty mask is correct there. So the arm is held by its own text,
    /// the way the crossterm reads above are -- split across `concat!`
    /// pieces so the whole of it exists nowhere but at the definition, and
    /// a revert that leaves the constant empty on Darwin fails here rather
    /// than on the one host that would notice.
    #[test]
    fn darwin_asks_the_hangup_poll_for_an_event_its_kqueue_can_watch() {
        let source = include_str!("input.rs");
        let arm = concat!(
            "#[cfg(target_vendor = \"apple\")]\n",
            "const HANGUP_EVENTS: rustix::event::PollFlags",
            " = rustix::event::PollFlags::IN;\n"
        );
        assert!(
            source.contains(arm),
            "the Darwin mask is not `POLLIN`: an empty mask registers no \
             kqueue filter there, so a hung-up terminal and a closed \
             descriptor both answer `revents=0` and the session stays"
        );
    }

    /// The mask is the whole of what the hangup question asks the kernel,
    /// and on Darwin an empty one asks nothing: `poll(2)` registers a
    /// kqueue filter per asked-for event, so a gone descriptor read as
    /// quiet there and the session stayed. A pipe stands in for the
    /// terminal because both kernels answer a closed far end on one exactly
    /// as they answer it on a pty slave, and a pipe needs no pty device.
    #[test]
    fn a_descriptor_whose_far_end_closed_reads_as_hung_up() {
        let (read, write) = rustix::pipe::pipe().unwrap();
        assert!(
            !terminal_hungup(read.as_fd()),
            "a live far end with nothing ready is not a hangup"
        );
        drop(write);
        wait_readable(read.as_fd());
        assert!(
            terminal_hungup(read.as_fd()),
            "a closed far end answers POLLHUP for a mask the kernel watches"
        );
    }

    /// The verdict reads the three hangup flags and nothing else, so a
    /// descriptor with a keystroke waiting on it is still a live terminal.
    ///
    /// The mask is what makes this askable at all: Darwin's arm asks for
    /// `POLLIN` so that `EVFILT_READ` is registered, which means a ready
    /// descriptor answers the poll with `n > 0` and `POLLIN` alone there.
    /// A verdict that stopped at the poll's own count would end the
    /// session on the user's next key -- on the one platform whose mask
    /// exists to make a hangup visible. Green by construction on the empty
    /// mask, where a ready descriptor answers `n = 0`; the Apple leg is
    /// the one this case is for.
    #[test]
    fn a_descriptor_with_bytes_ready_on_it_is_not_a_hangup() {
        let (read, write) = rustix::pipe::pipe().unwrap();
        rustix::io::write(&write, b"k").unwrap();
        assert!(
            !terminal_hungup(read.as_fd()),
            "a live far end with a byte ready reads as hung up, so the \
             verdict is reading the poll's own answer rather than \
             POLLHUP, POLLERR and POLLNVAL"
        );
    }

    /// The default is nvim's own, so a session whose engine never relays
    /// anything still waits exactly as long as nvim would before reading a
    /// half-arrived key code as the Escape key.
    #[test]
    fn the_escape_timeout_starts_at_nvims_own_default() {
        assert_eq!(DEFAULT_ESCAPE_TIMEOUT, Duration::from_millis(50));
    }

    /// The three answers the relayed wait produces, each of which is a
    /// wedged session if it drifts: a run that stops short is given up on
    /// at the user's own `ttimeoutlen`, a zero wait is already out the
    /// moment it is armed, and a paste is bounded by its own closing
    /// sequence rather than by a keystroke timeout that would type the
    /// rest of the payload as commands.
    #[test]
    fn the_relayed_wait_decides_when_a_short_run_is_given_up_on() {
        let now = std::time::Instant::now();
        let unfinished = (b"\x1b[".to_vec(), now);
        assert_eq!(
            escape_deadline(Some(&unfinished), Duration::from_millis(120), false),
            Some(now + Duration::from_millis(120))
        );
        assert_eq!(
            escape_deadline(Some(&unfinished), Duration::ZERO, false),
            Some(now),
            "both of nvim's sentinels arrive as zero, which is due at once"
        );
        assert_eq!(
            escape_deadline(None, DEFAULT_ESCAPE_TIMEOUT, false),
            None,
            "nothing is waiting, so nothing bounds the loop's sleep"
        );
        let paste = (b"\x1b[200~half a file".to_vec(), now);
        assert_eq!(
            escape_deadline(Some(&paste), DEFAULT_ESCAPE_TIMEOUT, false),
            None,
            "a paste slower than the wait must never be typed as commands"
        );
        let folded = (b"\x1b\x1b[200~half a file".to_vec(), now);
        assert_eq!(
            escape_deadline(Some(&folded), DEFAULT_ESCAPE_TIMEOUT, false),
            None,
            "an Escape in front of an opener does not make the paste a run \
             a keystroke timeout may flush"
        );
        let head = (b"\x1b[?62;".to_vec(), now);
        assert_eq!(
            escape_deadline(Some(&head), Duration::from_millis(120), false),
            Some(now + Duration::from_millis(120)),
            "typed with no question waiting, it is a person's keys"
        );
        assert_eq!(
            escape_deadline(Some(&head), Duration::from_millis(120), true),
            Some(now + crate::tiers::PROBE_HARD_CAP),
            "the head of an answer view asked for waits for its end"
        );
    }
}
