//! A libmpv made of Rust functions, for tests of the code that drives one.
//!
//! Every player it creates shares the one [`Script`], so a test that uses it
//! holds [`serial`] for its whole run.

#![allow(unsafe_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::{
    Lib, RawEvent, RawProperty, RenderParam, UpdateFn, EVENT_NONE, EVENT_PROPERTY_CHANGE,
    FORMAT_DOUBLE, FORMAT_STRING,
};

/// What the stand-in does, and what it saw.
#[derive(Debug, Default)]
pub(crate) struct Script {
    /// The player's `pause`.
    pub(crate) paused: bool,
    /// What `terminal` and `input-terminal` read.
    pub(crate) terminal: bool,
    /// Every option set, in order.
    pub(crate) options: Vec<(String, String)>,
    /// Every command run, in order, recorded as it is called.
    pub(crate) commands: Vec<Vec<String>>,
    /// How many commands have returned. A command is recorded before it
    /// blocks on [`hang_commands`](Self::hang_commands), so one recorded is
    /// not yet one that has returned.
    pub(crate) returned: usize,
    /// A command blocks while this holds.
    pub(crate) hang_commands: bool,
    /// Destroying a player blocks while this holds.
    pub(crate) hang_destroy: bool,
    /// Initializing a player blocks while this holds.
    pub(crate) hang_init: bool,
    /// Whether a player's initialize has returned.
    pub(crate) initialized: bool,
    /// How many commands were run on a player not yet initialized.
    pub(crate) before_init: usize,
    /// Each wait that brings nothing else reports a moved `time-pos`.
    pub(crate) ticking: bool,
    /// Every property observed, with the id it was observed under.
    pub(crate) observed: Vec<(String, u64)>,
    /// How many waits have returned.
    pub(crate) waits: usize,
    /// How many players were created.
    pub(crate) created: usize,
    /// How many players were destroyed.
    pub(crate) destroyed: usize,
    /// A wake-up the next wait has not answered yet.
    pub(crate) woken: bool,
    /// The last `time-pos` reported, in seconds.
    pub(crate) position: f64,
    /// A `current-ao` the next wait reports, once it is observed.
    pub(crate) ao: Option<&'static CStr>,
}

static SCRIPT: Mutex<Option<Script>> = Mutex::new(None);
static CHANGED: Condvar = Condvar::new();
static SERIAL: Mutex<()> = Mutex::new(());

/// The longest one wait sleeps before it returns with nothing.
const TICK: Duration = Duration::from_millis(20);

/// Held by a test for as long as it drives the stand-in, with the script
/// reset to `script`.
pub(crate) fn serial(script: Script) -> MutexGuard<'static, ()> {
    let guard = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
    *lock() = Some(script);
    guard
}

/// Runs `edit` on the script and wakes anything blocked on it.
pub(crate) fn with<T>(edit: impl FnOnce(&mut Script) -> T) -> T {
    let mut held = lock();
    let out = edit(held.get_or_insert_with(Script::default));
    CHANGED.notify_all();
    out
}

/// Waits up to `bound` for `ready` to hold of the script.
pub(crate) fn until(bound: Duration, mut ready: impl FnMut(&Script) -> bool) -> bool {
    let deadline = Instant::now() + bound;
    let mut held = lock();
    loop {
        if ready(held.get_or_insert_with(Script::default)) {
            return true;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        held = CHANGED
            .wait_timeout(held, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

/// The stand-in, as a run's options open it.
pub(crate) fn library() -> Result<&'static Lib, String> {
    Ok(&LIB)
}

static LIB: Lib = Lib {
    create,
    initialize,
    terminate_destroy,
    set_option_string,
    command,
    observe_property,
    wait_event,
    wakeup,
    error_string,
    get_property,
    render_create,
    render_set_update_callback,
    render_update,
    render_render,
    render_free,
    api_version: (2, 0),
};

fn lock() -> MutexGuard<'static, Option<Script>> {
    SCRIPT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Blocks while `hang` holds of the script.
fn hold_while(mut held: MutexGuard<'static, Option<Script>>, hang: fn(&Script) -> bool) {
    while held.as_ref().is_some_and(hang) {
        held = CHANGED.wait(held).unwrap_or_else(PoisonError::into_inner);
    }
}

/// The text `ptr` points to.
///
/// # Safety
///
/// `ptr` is a NUL-terminated string that outlives the call.
unsafe fn text(ptr: *const c_char) -> String {
    // SAFETY: the caller's promise.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

extern "C" fn create() -> *mut c_void {
    with(|script| script.created += 1);
    Box::into_raw(Box::new(0_u8)).cast()
}

extern "C" fn initialize(_: *mut c_void) -> c_int {
    with(|script| script.initialized = false);
    hold_while(lock(), |script| script.hang_init);
    with(|script| script.initialized = true);
    0
}

extern "C" fn terminate_destroy(ctx: *mut c_void) {
    hold_while(lock(), |script| script.hang_destroy);
    // SAFETY: `ctx` came from `create` and is destroyed once.
    drop(unsafe { Box::from_raw(ctx.cast::<u8>()) });
    with(|script| script.destroyed += 1);
}

extern "C" fn set_option_string(
    _: *mut c_void,
    name: *const c_char,
    value: *const c_char,
) -> c_int {
    // SAFETY: both are NUL-terminated strings the caller owns.
    let pair = unsafe { (text(name), text(value)) };
    with(|script| script.options.push(pair));
    0
}

extern "C" fn command(_: *mut c_void, args: *mut *const c_char) -> c_int {
    let mut words = Vec::new();
    // SAFETY: `args` is a null-terminated array of NUL-terminated strings.
    unsafe {
        let mut at = args;
        while !(*at).is_null() {
            words.push(text(*at));
            at = at.add(1);
        }
    }
    with(|script| {
        script.before_init += usize::from(!script.initialized);
        script.commands.push(words.clone());
    });
    hold_while(lock(), |script| script.hang_commands);
    with(|script| {
        script.returned += 1;
        match words.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["cycle", "pause"] => script.paused = !script.paused,
            ["set", "pause", "yes"] => script.paused = true,
            ["set", "pause", "no"] => script.paused = false,
            _ => {}
        }
    });
    0
}

extern "C" fn observe_property(_: *mut c_void, id: u64, name: *const c_char, _: c_int) -> c_int {
    // SAFETY: `name` is a NUL-terminated string the caller owns.
    let name = unsafe { text(name) };
    with(|script| script.observed.push((name, id)));
    0
}

extern "C" fn wait_event(_: *mut c_void, timeout: f64) -> *mut RawEvent {
    let bound = if timeout < 0.0 {
        TICK
    } else {
        Duration::from_secs_f64(timeout).min(TICK)
    };
    let mut held = lock();
    let script = held.get_or_insert_with(Script::default);
    if !script.woken {
        held = CHANGED
            .wait_timeout(held, bound)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
    let script = held.get_or_insert_with(Script::default);
    script.woken = false;
    script.waits += 1;
    let id_of = |script: &Script, name: &str| {
        script
            .observed
            .iter()
            .find(|(observed, _)| observed == name)
            .map_or(0, |(_, id)| *id)
    };
    let ao = id_of(script, "current-ao");
    let event = if let Some(name) = script.ao.filter(|_| ao != 0) {
        script.ao = None;
        let text = Box::into_raw(Box::new(name.as_ptr()));
        property(ao, FORMAT_STRING, text.cast())
    } else if script.ticking {
        script.position += 0.1;
        let id = id_of(script, "time-pos");
        let at = Box::into_raw(Box::new(script.position));
        property(id, FORMAT_DOUBLE, at.cast())
    } else {
        event(EVENT_NONE, 0, std::ptr::null_mut())
    };
    CHANGED.notify_all();
    event
}

/// A leaked event: a test's handful of waits leak a few bytes each, which
/// keeps every pointer the caller reads valid without tracking it.
fn event(id: c_int, reply: u64, data: *mut c_void) -> *mut RawEvent {
    Box::into_raw(Box::new(RawEvent {
        event_id: id,
        _error: 0,
        reply_userdata: reply,
        data,
    }))
}

fn property(id: u64, format: c_int, data: *mut c_void) -> *mut RawEvent {
    let raw = Box::into_raw(Box::new(RawProperty {
        _name: c"stand-in".as_ptr(),
        format,
        data,
    }));
    event(EVENT_PROPERTY_CHANGE, id, raw.cast())
}

extern "C" fn wakeup(_: *mut c_void) {
    with(|script| script.woken = true);
}

extern "C" fn error_string(_: c_int) -> *const c_char {
    c"stand-in error".as_ptr()
}

extern "C" fn get_property(
    _: *mut c_void,
    name: *const c_char,
    _: c_int,
    data: *mut c_void,
) -> c_int {
    // SAFETY: `name` is a NUL-terminated string the caller owns.
    let name = unsafe { text(name) };
    let value = with(|script| match name.as_str() {
        "pause" => Some(script.paused),
        "terminal" | "input-terminal" => Some(script.terminal),
        _ => None,
    });
    match value {
        Some(value) => {
            // SAFETY: a flag is read into the `int` `data` points to.
            unsafe { *data.cast::<c_int>() = c_int::from(value) };
            0
        }
        None => -8,
    }
}

/// The stand-in draws nothing: a run that asks it for a renderer is refused,
/// as by a libmpv built without one.
extern "C" fn render_create(_: *mut *mut c_void, _: *mut c_void, _: *mut RenderParam) -> c_int {
    -1
}

extern "C" fn render_set_update_callback(_: *mut c_void, _: Option<UpdateFn>, _: *mut c_void) {}

extern "C" fn render_update(_: *mut c_void) -> u64 {
    0
}

extern "C" fn render_render(_: *mut c_void, _: *mut RenderParam) -> c_int {
    -1
}

extern "C" fn render_free(_: *mut c_void) {}
