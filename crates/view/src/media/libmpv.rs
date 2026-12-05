//! libmpv, opened at run time with the platform loader.
//!
//! Nothing links libmpv at build time, so a host without it runs view as
//! before and reads the in-pane player as unavailable. The library is opened
//! once and kept for the life of the process: libmpv starts threads of its
//! own that outlive any one player, so closing it is unsound.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

/// The client API major version this code is written for: `libmpv.so.2`.
/// A library that reports another major has changed what these calls mean.
#[cfg(unix)]
const API_MAJOR: u64 = 2;

/// The names the platform loader is asked for, in order.
#[cfg(target_os = "macos")]
pub(crate) const LIBRARY_NAMES: &[&str] = &[
    "libmpv.2.dylib",
    "/opt/homebrew/lib/libmpv.2.dylib",
    "/usr/local/lib/libmpv.2.dylib",
];
/// The names the platform loader is asked for, in order.
#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) const LIBRARY_NAMES: &[&str] = &["libmpv.so.2", "libmpv.so"];
/// The names the platform loader is asked for: none, since this build
/// opens libmpv on Unix alone.
#[cfg(not(unix))]
pub(crate) const LIBRARY_NAMES: &[&str] = &[];

const EVENT_NONE: c_int = 0;
const EVENT_SHUTDOWN: c_int = 1;
const EVENT_END_FILE: c_int = 7;
const EVENT_FILE_LOADED: c_int = 8;
const EVENT_PROPERTY_CHANGE: c_int = 22;
const END_FILE_REASON_ERROR: c_int = 4;
const FORMAT_NONE: c_int = 0;
const FORMAT_STRING: c_int = 1;
const FORMAT_FLAG: c_int = 3;
const FORMAT_INT64: c_int = 4;
const FORMAT_DOUBLE: c_int = 5;
const RENDER_PARAM_INVALID: c_int = 0;
const RENDER_PARAM_API_TYPE: c_int = 1;
const RENDER_PARAM_SKIP_RENDERING: c_int = 13;
const RENDER_PARAM_SW_SIZE: c_int = 17;
const RENDER_PARAM_SW_FORMAT: c_int = 18;
const RENDER_PARAM_SW_STRIDE: c_int = 19;
const RENDER_PARAM_SW_POINTER: c_int = 20;
const RENDER_UPDATE_FRAME: u64 = 1;
const RENDER_API_TYPE_SW: &CStr = c"sw";
/// Four bytes a pixel, red first, and a fourth byte holding whatever was
/// there before, which is why every pixel's alpha is set after a render.
const RENDER_SW_FORMAT: &CStr = c"rgb0";
/// The bytes one `rgb0` pixel takes.
const RENDER_SW_PIXEL_BYTES: usize = 4;
/// The boundary a frame's memory and each of its rows start on. `rgb0`
/// needs four; libmpv's software renderer is fastest at 64.
const RENDER_SW_ROW_ALIGN: usize = 64;

/// `mpv_event`.
#[repr(C)]
struct RawEvent {
    event_id: c_int,
    _error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

/// `mpv_event_property`.
#[repr(C)]
struct RawProperty {
    _name: *const c_char,
    format: c_int,
    data: *mut c_void,
}

/// `mpv_render_param`.
#[repr(C)]
struct RenderParam {
    kind: c_int,
    data: *mut c_void,
}

/// `mpv_render_update_fn`.
type UpdateFn = unsafe extern "C" fn(*mut c_void);

/// The leading fields of `mpv_event_end_file`, the only ones read.
#[repr(C)]
struct RawEndFile {
    reason: c_int,
    error: c_int,
}

/// The entry points this code calls, bound from the loaded library.
pub(crate) struct Lib {
    create: unsafe extern "C" fn() -> *mut c_void,
    initialize: unsafe extern "C" fn(*mut c_void) -> c_int,
    terminate_destroy: unsafe extern "C" fn(*mut c_void),
    set_option_string: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int,
    command: unsafe extern "C" fn(*mut c_void, *mut *const c_char) -> c_int,
    observe_property: unsafe extern "C" fn(*mut c_void, u64, *const c_char, c_int) -> c_int,
    wait_event: unsafe extern "C" fn(*mut c_void, f64) -> *mut RawEvent,
    wakeup: unsafe extern "C" fn(*mut c_void),
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
    get_property: unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut c_void) -> c_int,
    render_create: unsafe extern "C" fn(*mut *mut c_void, *mut c_void, *mut RenderParam) -> c_int,
    render_set_update_callback: unsafe extern "C" fn(*mut c_void, Option<UpdateFn>, *mut c_void),
    render_update: unsafe extern "C" fn(*mut c_void) -> u64,
    render_render: unsafe extern "C" fn(*mut c_void, *mut RenderParam) -> c_int,
    render_free: unsafe extern "C" fn(*mut c_void),
    /// The client API version the library reported, as `(major, minor)`.
    api_version: (u64, u64),
}

impl Lib {
    /// The client API version the library reported, as `(major, minor)`.
    pub(crate) fn api_version(&self) -> (u64, u64) {
        self.api_version
    }
}

/// Opens the first of `names` the platform loader finds that is a libmpv
/// this code can drive, or says why none was, one reason per name.
///
/// # Errors
///
/// Every name failed: the loader found no such library, a symbol is
/// missing, or the library speaks a client API major other than 2.
pub(crate) fn load(names: &[&str]) -> Result<Lib, String> {
    let mut why = Vec::new();
    for name in names {
        match open(name) {
            Ok(lib) => return Ok(lib),
            Err(reason) => why.push(reason),
        }
    }
    if why.is_empty() {
        why.push("this platform has no libmpv to open".to_owned());
    }
    Err(why.join("; "))
}

#[cfg(unix)]
fn open(name: &str) -> Result<Lib, String> {
    let cname = CString::new(name).map_err(|_| format!("{name}: a NUL in the name"))?;
    // SAFETY: `cname` is a NUL-terminated string that outlives the call, and
    // dlopen takes no other pointer.
    #[allow(unsafe_code)]
    let handle = unsafe { libc::dlopen(cname.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return Err(format!("{name}: {}", loader_error()));
    }
    let bound = bind(handle).map_err(|why| format!("{name}: {why}"));
    if bound.is_err() {
        // SAFETY: `handle` came from the dlopen above, nothing bound from it
        // survives the failed bind, and it is closed once.
        #[allow(unsafe_code)]
        let _ = unsafe { libc::dlclose(handle) };
    }
    bound
}

#[cfg(not(unix))]
fn open(name: &str) -> Result<Lib, String> {
    Err(format!("{name}: this platform has no libmpv to open"))
}

/// The loader's own words for its last failure on this thread.
#[cfg(unix)]
fn loader_error() -> String {
    // SAFETY: dlerror returns null or a NUL-terminated string the loader owns
    // until the next loader call on this thread, and it is copied out before
    // any other.
    #[allow(unsafe_code)]
    unsafe {
        let text = libc::dlerror();
        if text.is_null() {
            "the loader gave no reason".to_owned()
        } else {
            CStr::from_ptr(text).to_string_lossy().into_owned()
        }
    }
}

#[cfg(unix)]
fn bind(handle: *mut c_void) -> Result<Lib, String> {
    // SAFETY: each type below is the function pointer type of the C
    // declaration of the symbol beside it in mpv/client.h and mpv/render.h
    // (client API 2).
    #[allow(unsafe_code)]
    let (version, lib) = unsafe {
        let version: unsafe extern "C" fn() -> std::ffi::c_ulong =
            symbol(handle, c"mpv_client_api_version")?;
        let lib = Lib {
            create: symbol(handle, c"mpv_create")?,
            initialize: symbol(handle, c"mpv_initialize")?,
            terminate_destroy: symbol(handle, c"mpv_terminate_destroy")?,
            set_option_string: symbol(handle, c"mpv_set_option_string")?,
            command: symbol(handle, c"mpv_command")?,
            observe_property: symbol(handle, c"mpv_observe_property")?,
            wait_event: symbol(handle, c"mpv_wait_event")?,
            wakeup: symbol(handle, c"mpv_wakeup")?,
            error_string: symbol(handle, c"mpv_error_string")?,
            get_property: symbol(handle, c"mpv_get_property")?,
            render_create: symbol(handle, c"mpv_render_context_create")?,
            render_set_update_callback: symbol(handle, c"mpv_render_context_set_update_callback")?,
            render_update: symbol(handle, c"mpv_render_context_update")?,
            render_render: symbol(handle, c"mpv_render_context_render")?,
            render_free: symbol(handle, c"mpv_render_context_free")?,
            api_version: (0, 0),
        };
        (version, lib)
    };
    // SAFETY: mpv_client_api_version takes nothing and only returns a number.
    // `c_ulong` is 32 bits wide on a 32-bit target, where the widening is real.
    #[allow(unsafe_code, clippy::useless_conversion)]
    let version = u64::from(unsafe { version() });
    let major = version >> 16;
    if major != API_MAJOR {
        return Err(format!(
            "it speaks libmpv client API {major}.{}, and view is written for {API_MAJOR}.x",
            version & 0xffff
        ));
    }
    Ok(Lib {
        api_version: (major, version & 0xffff),
        ..lib
    })
}

/// The address of `name` in `handle`, as the function pointer type `T`.
///
/// # Safety
///
/// `T` is the function pointer type of `name`'s C declaration.
#[cfg(unix)]
#[allow(unsafe_code)]
unsafe fn symbol<T: Copy>(handle: *mut c_void, name: &CStr) -> Result<T, String> {
    if std::mem::size_of::<T>() != std::mem::size_of::<*mut c_void>() {
        return Err(format!("{} is no function pointer", name.to_string_lossy()));
    }
    // SAFETY: `handle` is a live dlopen handle and `name` is NUL-terminated.
    let address = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if address.is_null() {
        return Err(format!("it lacks {}", name.to_string_lossy()));
    }
    // SAFETY: the sizes match, the address is non-null, and the caller
    // promises `T` is the symbol's own function pointer type.
    Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&address) })
}

/// A property's type, as it is asked for and handed back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    /// Yes or no.
    Flag,
    /// A whole number.
    Int,
    /// A fractional number.
    Double,
    /// Text.
    Text,
}

impl Format {
    fn raw(self) -> c_int {
        match self {
            Format::Flag => FORMAT_FLAG,
            Format::Int => FORMAT_INT64,
            Format::Double => FORMAT_DOUBLE,
            Format::Text => FORMAT_STRING,
        }
    }
}

/// A property's new value.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Value {
    /// [`Format::Flag`].
    Flag(bool),
    /// [`Format::Int`].
    Int(i64),
    /// [`Format::Double`].
    Double(f64),
    /// [`Format::Text`].
    Text(String),
    /// The property has no value now, as `duration` before a file loads.
    Unavailable,
}

/// What one wait on the player brought.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Event {
    /// Nothing came within the wait, or a wake-up ended it.
    Timeout,
    /// The player is shutting down: the list ended, or it was asked to quit.
    Shutdown,
    /// A file started playing.
    FileLoaded,
    /// A file stopped playing, with why when it failed.
    EndFile {
        /// mpv's reason for a failure, or `None` for any other end.
        failed: Option<String>,
    },
    /// An observed property changed.
    Property {
        /// The id it was observed under.
        id: u64,
        /// Its new value.
        value: Value,
    },
    /// Anything else, which nothing here reads.
    Other,
}

/// An `mpv_handle` another thread may wake or command while it lives.
struct Ctx(*mut c_void);

// SAFETY: the one call made through a `Ctx` from another thread is
// mpv_wakeup, which the client API allows from any thread, and `Wake` clears
// its `Ctx` under its lock before the handle is destroyed.
#[allow(unsafe_code)]
unsafe impl Send for Ctx {}

/// Reaches a player from a thread other than the one that waits on it, for
/// as long as the player lives and no longer.
#[derive(Default)]
pub(crate) struct Wake {
    ctx: Mutex<Option<(&'static Lib, Ctx)>>,
}

impl Wake {
    /// Ends the player's current wait at once, or its next one when it is
    /// not waiting. Does nothing once the player is gone.
    pub(crate) fn wake(&self) {
        let held = self.ctx.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((lib, ctx)) = held.as_ref() {
            // SAFETY: the handle is live while it sits in the slot, which is
            // emptied under this lock before it is destroyed.
            #[allow(unsafe_code)]
            unsafe {
                (lib.wakeup)(ctx.0);
            }
        }
    }
}

/// One libmpv player, used from the thread that created it.
pub(crate) struct Player {
    lib: &'static Lib,
    ctx: *mut c_void,
    wake: OnceLock<Arc<Wake>>,
}

impl Player {
    /// Creates a player that no other thread reaches until
    /// [`publish`](Self::publish).
    ///
    /// # Errors
    ///
    /// libmpv could not create one.
    pub(crate) fn create(lib: &'static Lib) -> Result<Self, String> {
        // SAFETY: mpv_create takes nothing and returns a new handle or null.
        #[allow(unsafe_code)]
        let ctx = unsafe { (lib.create)() };
        if ctx.is_null() {
            return Err("libmpv could not create a player".to_owned());
        }
        Ok(Self {
            lib,
            ctx,
            wake: OnceLock::new(),
        })
    }

    /// Lets `wake` reach the player from other threads, from now until it
    /// is dropped. A player is published once; a second call does nothing.
    pub(crate) fn publish(&self, wake: &Arc<Wake>) {
        if self.wake.set(Arc::clone(wake)).is_ok() {
            *wake.ctx.lock().unwrap_or_else(PoisonError::into_inner) =
                Some((self.lib, Ctx(self.ctx)));
        }
    }

    /// Sets option `name` to `value`, before or after
    /// [`initialize`](Self::initialize).
    ///
    /// # Errors
    ///
    /// mpv refused the option or its value.
    pub(crate) fn set_option(&self, name: &str, value: &str) -> Result<(), String> {
        let (cname, cvalue) = (c_text(name.as_bytes())?, c_text(value.as_bytes())?);
        // SAFETY: the handle is live, and both strings are NUL-terminated
        // and outlive the call.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.lib.set_option_string)(self.ctx, cname.as_ptr(), cvalue.as_ptr()) };
        self.check(rc)
            .map_err(|why| format!("{name}={value}: {why}"))
    }

    /// Starts the player with the options set so far.
    ///
    /// # Errors
    ///
    /// mpv could not start, as with an option value it cannot use.
    pub(crate) fn initialize(&self) -> Result<(), String> {
        // SAFETY: the handle is live and not yet initialized.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.lib.initialize)(self.ctx) };
        self.check(rc)
    }

    /// Runs `args` as an mpv command.
    ///
    /// # Errors
    ///
    /// mpv refused the command, or an argument holds a NUL.
    pub(crate) fn command(&self, args: &[&[u8]]) -> Result<(), String> {
        let owned = args
            .iter()
            .map(|arg| c_text(arg))
            .collect::<Result<Vec<_>, _>>()?;
        let mut pointers: Vec<*const c_char> = owned.iter().map(|arg| arg.as_ptr()).collect();
        pointers.push(std::ptr::null());
        // SAFETY: the handle is live, and the array is null-terminated and
        // points to NUL-terminated strings that outlive the call.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.lib.command)(self.ctx, pointers.as_mut_ptr()) };
        self.check(rc)
    }

    /// The value of the yes-or-no property `name` now.
    ///
    /// # Errors
    ///
    /// mpv has no such property, or it is not a yes-or-no one.
    pub(crate) fn flag(&self, name: &str) -> Result<bool, String> {
        let cname = c_text(name.as_bytes())?;
        let mut value: c_int = 0;
        // SAFETY: the handle is live, `cname` is NUL-terminated and outlives
        // the call, and a flag is written as the `int` `value` points to.
        #[allow(unsafe_code)]
        let rc = unsafe {
            (self.lib.get_property)(
                self.ctx,
                cname.as_ptr(),
                FORMAT_FLAG,
                std::ptr::addr_of_mut!(value).cast(),
            )
        };
        self.check(rc).map_err(|why| format!("{name}: {why}"))?;
        Ok(value != 0)
    }

    /// Asks for an [`Event::Property`] under `id` each time `name` changes,
    /// and one with its value now.
    ///
    /// # Errors
    ///
    /// mpv refused the observation.
    pub(crate) fn observe(&self, id: u64, name: &str, format: Format) -> Result<(), String> {
        let cname = c_text(name.as_bytes())?;
        // SAFETY: the handle is live and `cname` is NUL-terminated and
        // outlives the call.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.lib.observe_property)(self.ctx, id, cname.as_ptr(), format.raw()) };
        self.check(rc).map_err(|why| format!("{name}: {why}"))
    }

    /// Waits up to `timeout` for the next event, or until one comes with
    /// `None`.
    pub(crate) fn wait(&self, timeout: Option<Duration>) -> Event {
        let seconds = timeout.map_or(-1.0, |timeout| timeout.as_secs_f64());
        // SAFETY: the handle is live and this is the one thread that waits
        // on it. The event and everything it points to stay valid until the
        // next wait, and are copied out here before this returns.
        #[allow(unsafe_code)]
        unsafe {
            let event = (self.lib.wait_event)(self.ctx, seconds);
            match event.as_ref() {
                None => Event::Timeout,
                Some(event) => self.decode(event),
            }
        }
    }

    /// The owned form of `event`.
    ///
    /// # Safety
    ///
    /// `event` is the one the last wait returned, so its data pointer is
    /// valid and of the type its id names.
    #[allow(unsafe_code)]
    unsafe fn decode(&self, event: &RawEvent) -> Event {
        match event.event_id {
            EVENT_NONE => Event::Timeout,
            EVENT_SHUTDOWN => Event::Shutdown,
            EVENT_FILE_LOADED => Event::FileLoaded,
            EVENT_END_FILE => {
                // SAFETY: an end-file event carries an mpv_event_end_file.
                let end = unsafe { event.data.cast::<RawEndFile>().as_ref() };
                Event::EndFile {
                    failed: end
                        .filter(|end| end.reason == END_FILE_REASON_ERROR)
                        .map(|end| error_text(self.lib, end.error)),
                }
            }
            EVENT_PROPERTY_CHANGE => {
                // SAFETY: a property-change event carries an
                // mpv_event_property whose data matches its format.
                let value = unsafe {
                    event
                        .data
                        .cast::<RawProperty>()
                        .as_ref()
                        .map_or(Value::Unavailable, |property| property_value(property))
                };
                Event::Property {
                    id: event.reply_userdata,
                    value,
                }
            }
            _ => Event::Other,
        }
    }

    fn check(&self, rc: c_int) -> Result<(), String> {
        check(self.lib, rc)
    }

    /// What a [`Picture`] is made from on another thread. The player has to
    /// outlive every picture made from it, since a render context freed
    /// after its player is undefined behaviour in libmpv.
    pub(crate) fn picture_source(&self) -> Source {
        Source {
            lib: self.lib,
            ctx: self.ctx,
        }
    }
}

fn check(lib: &Lib, rc: c_int) -> Result<(), String> {
    if rc < 0 {
        Err(error_text(lib, rc))
    } else {
        Ok(())
    }
}

/// A player's handle, carried to the thread that draws its pictures.
pub(crate) struct Source {
    lib: &'static Lib,
    ctx: *mut c_void,
}

// SAFETY: the client API is thread-safe for a live handle, and the one call
// made through a `Source` is mpv_render_context_create, while the player it
// came from is alive.
#[allow(unsafe_code)]
unsafe impl Send for Source {}

/// What a render context calls when a new frame waits. It runs on one of
/// libmpv's own threads and may call nothing of libmpv.
pub(crate) type Notify = Box<dyn Fn() + Send + Sync>;

/// A player's software renderer: frames drawn into memory view owns, used
/// from the one thread that made it.
pub(crate) struct Picture {
    lib: &'static Lib,
    ctx: *mut c_void,
    /// Boxed so the address libmpv holds stays put; dropped after the
    /// render context is freed, which ends the calls into it.
    _notify: Box<Notify>,
}

impl Picture {
    /// The software renderer of `source`'s player, calling `notify` each
    /// time a new frame waits.
    ///
    /// # Errors
    ///
    /// libmpv refused a render context, as for a player that already has
    /// one.
    pub(crate) fn create(source: Source, notify: Notify) -> Result<Self, String> {
        let Source { lib, ctx: handle } = source;
        let mut params = [
            RenderParam {
                kind: RENDER_PARAM_API_TYPE,
                data: RENDER_API_TYPE_SW.as_ptr().cast_mut().cast(),
            },
            RenderParam {
                kind: RENDER_PARAM_INVALID,
                data: std::ptr::null_mut(),
            },
        ];
        let mut ctx = std::ptr::null_mut();
        // SAFETY: the handle is live (the `Source` contract), `ctx` is a
        // place for the new context, and the parameter list ends with the
        // invalid entry and points to a NUL-terminated string that outlives
        // the call.
        #[allow(unsafe_code)]
        let rc = unsafe { (lib.render_create)(&mut ctx, handle, params.as_mut_ptr()) };
        check(lib, rc)?;
        if ctx.is_null() {
            return Err("libmpv made no render context".to_owned());
        }
        let notify = Box::new(notify);
        let data: *const Notify = &*notify;
        // SAFETY: the context is live; `on_update` reads `data` as the
        // `Notify` it points to, which the returned `Picture` owns and drops
        // only after the context is freed.
        #[allow(unsafe_code)]
        unsafe {
            (lib.render_set_update_callback)(ctx, Some(on_update), data.cast_mut().cast());
        }
        Ok(Self {
            lib,
            ctx,
            _notify: notify,
        })
    }

    /// Whether a new frame waits to be drawn, asked after each `notify`.
    pub(crate) fn update(&self) -> bool {
        // SAFETY: the context is live and used from this thread alone.
        #[allow(unsafe_code)]
        let flags = unsafe { (self.lib.render_update)(self.ctx) };
        flags & RENDER_UPDATE_FRAME != 0
    }

    /// Draws the newest frame, or the last one again when none is new,
    /// scaled into `width` by `height` pixels with its aspect kept and black
    /// bars where it does not fill them, as `rgb0` rows in `target`. The
    /// fourth byte of each pixel is left as libmpv leaves it.
    ///
    /// # Errors
    ///
    /// A side is zero or too long, or libmpv could not draw.
    pub(crate) fn render(
        &self,
        width: u32,
        height: u32,
        target: &mut SwTarget,
    ) -> Result<(), String> {
        let side = |n: u32| c_int::try_from(n).ok().filter(|n| *n > 0);
        let (Some(w), Some(h)) = (side(width), side(height)) else {
            return Err(format!("no frame can be {width}x{height} pixels"));
        };
        let Some((mut stride, rows)) = target.rows(width, height) else {
            return Err(format!("no memory holds a {width}x{height} frame"));
        };
        let mut size = [w, h];
        let mut params = [
            RenderParam {
                kind: RENDER_PARAM_SW_SIZE,
                data: size.as_mut_ptr().cast(),
            },
            RenderParam {
                kind: RENDER_PARAM_SW_FORMAT,
                data: RENDER_SW_FORMAT.as_ptr().cast_mut().cast(),
            },
            RenderParam {
                kind: RENDER_PARAM_SW_STRIDE,
                data: std::ptr::addr_of_mut!(stride).cast(),
            },
            RenderParam {
                kind: RENDER_PARAM_SW_POINTER,
                data: rows.as_mut_ptr().cast(),
            },
            RenderParam {
                kind: RENDER_PARAM_INVALID,
                data: std::ptr::null_mut(),
            },
        ];
        // SAFETY: the context is live and used from this thread alone. The
        // list ends with the invalid entry; the size is `int[2]`, the stride
        // a `size_t` of at least `width` pixels, and the pointer addresses
        // `stride * height` writable bytes starting on a 64-byte boundary
        // (`SwTarget::rows`), all of which outlive the call.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.lib.render_render)(self.ctx, params.as_mut_ptr()) };
        check(self.lib, rc)
    }

    /// Takes the newest frame without drawing it, so a frame view does not
    /// show keeps libmpv waiting no longer than a drawn one would.
    ///
    /// # Errors
    ///
    /// libmpv refused.
    pub(crate) fn skip(&self) -> Result<(), String> {
        let mut skip: c_int = 1;
        let mut params = [
            RenderParam {
                kind: RENDER_PARAM_SKIP_RENDERING,
                data: std::ptr::addr_of_mut!(skip).cast(),
            },
            RenderParam {
                kind: RENDER_PARAM_INVALID,
                data: std::ptr::null_mut(),
            },
        ];
        // SAFETY: the context is live and used from this thread alone, and
        // the list ends with the invalid entry and points to an `int` that
        // outlives the call.
        #[allow(unsafe_code)]
        let rc = unsafe { (self.lib.render_render)(self.ctx, params.as_mut_ptr()) };
        check(self.lib, rc)
    }
}

/// One 64-byte block of a [`SwTarget`]: its alignment is what puts the
/// target's memory on a 64-byte boundary, whatever the allocator does.
#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct Block([u8; RENDER_SW_ROW_ALIGN]);

/// Memory a [`Picture`] draws into, kept by the thread that draws: each row
/// padded to a whole number of 64-byte blocks, so the memory and every row
/// start on a 64-byte boundary.
#[derive(Default)]
pub(crate) struct SwTarget {
    blocks: Vec<Block>,
}

impl SwTarget {
    /// The stride and the rows of a `width` by `height` frame, the memory
    /// grown to hold them, or `None` for an empty or overlong frame.
    pub(crate) fn rows(&mut self, width: u32, height: u32) -> Option<(usize, &mut [u8])> {
        if width == 0 || height == 0 {
            return None;
        }
        let stride = (width as usize)
            .checked_mul(RENDER_SW_PIXEL_BYTES)?
            .checked_next_multiple_of(RENDER_SW_ROW_ALIGN)?;
        let len = stride.checked_mul(height as usize)?;
        let blocks = len / RENDER_SW_ROW_ALIGN;
        if self.blocks.len() < blocks {
            self.blocks.resize(blocks, Block([0; RENDER_SW_ROW_ALIGN]));
        }
        let all = self.blocks.as_mut_slice();
        // SAFETY: a `Block` is 64 bytes of `u8` with no padding (`repr(C)`
        // over a byte array whose length is its alignment), so `blocks`
        // blocks are `len` initialized bytes, any value of which is a valid
        // `u8`, borrowed mutably from `self` for the slice's lifetime.
        #[allow(unsafe_code)]
        let bytes = unsafe { std::slice::from_raw_parts_mut(all.as_mut_ptr().cast::<u8>(), len) };
        Some((stride, bytes))
    }

    /// Copies the `width` by `height` frame last drawn by [`Self::rows`]'s
    /// layout into `out`, packed: four bytes a pixel, no padding.
    pub(crate) fn copy_into(&mut self, width: u32, height: u32, out: &mut [u8]) {
        let packed = width as usize * RENDER_SW_PIXEL_BYTES;
        let Some((stride, rows)) = self.rows(width, height) else {
            return;
        };
        for (row, out) in rows.chunks(stride).zip(out.chunks_mut(packed)) {
            let len = out.len().min(row.len());
            out[..len].copy_from_slice(&row[..len]);
        }
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        // SAFETY: the context is live, used from this thread alone, and
        // freed once; its player is still alive (the `Source` contract).
        // No update call reaches the `Notify` once this returns.
        #[allow(unsafe_code)]
        unsafe {
            (self.lib.render_free)(self.ctx);
        }
    }
}

/// The update callback: runs the [`Notify`] `data` points to.
extern "C" fn on_update(data: *mut c_void) {
    // SAFETY: `data` is the address of the `Notify` a live `Picture` owns,
    // set together with this callback and freed only after its context.
    #[allow(unsafe_code)]
    let notify = unsafe { data.cast::<Notify>().cast_const().as_ref() };
    if let Some(notify) = notify {
        notify();
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // emptied first, so no other thread reaches the handle once it is
        // being destroyed
        if let Some(wake) = self.wake.get() {
            let _ = wake
                .ctx
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
        }
        // SAFETY: the handle is live, no other thread can reach it now, and
        // it is destroyed once.
        #[allow(unsafe_code)]
        unsafe {
            (self.lib.terminate_destroy)(self.ctx);
        }
    }
}

/// The value `property` carries.
///
/// # Safety
///
/// `property.data` is null or points to a value of `property.format`.
#[allow(unsafe_code)]
unsafe fn property_value(property: &RawProperty) -> Value {
    let data = property.data;
    if property.format == FORMAT_NONE || data.is_null() {
        return Value::Unavailable;
    }
    // SAFETY: the data is non-null and of the type its format names.
    unsafe {
        match property.format {
            FORMAT_FLAG => Value::Flag(*data.cast::<c_int>() != 0),
            FORMAT_INT64 => Value::Int(*data.cast::<i64>()),
            FORMAT_DOUBLE => Value::Double(*data.cast::<f64>()),
            FORMAT_STRING => {
                let text = *data.cast::<*const c_char>();
                if text.is_null() {
                    Value::Unavailable
                } else {
                    Value::Text(CStr::from_ptr(text).to_string_lossy().into_owned())
                }
            }
            _ => Value::Unavailable,
        }
    }
}

/// mpv's own words for error code `code`.
fn error_text(lib: &Lib, code: c_int) -> String {
    // SAFETY: mpv_error_string returns a static NUL-terminated string for
    // any code, known or not.
    #[allow(unsafe_code)]
    unsafe {
        let text = (lib.error_string)(code);
        if text.is_null() {
            format!("mpv error {code}")
        } else {
            CStr::from_ptr(text).to_string_lossy().into_owned()
        }
    }
}

fn c_text(bytes: &[u8]) -> Result<CString, String> {
    CString::new(bytes).map_err(|_| "an argument holds a NUL byte".to_owned())
}

#[cfg(test)]
#[path = "libmpv/stand_in.rs"]
pub(crate) mod stand_in;
