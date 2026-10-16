//! The Windows half of `TtySnapshot`: the console modes a killed player
//! leaves behind are put back to the ones read before it ran.
//!
//! The standard handles are process state, so this file holds one test.
#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::os::windows::io::AsRawHandle;

use view_tui::terminal::TtySnapshot;
use windows_sys::Win32::System::Console::{
    AllocConsole, GetConsoleMode, GetStdHandle, SetConsoleMode, SetStdHandle, CONSOLE_MODE,
    ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_OUTPUT,
    ENABLE_VIRTUAL_TERMINAL_PROCESSING, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};

fn mode(handle: std::os::windows::io::RawHandle) -> CONSOLE_MODE {
    let mut mode = 0;
    // SAFETY: the handle is an open console handle this test owns, and the
    // mode is written into a local
    #[allow(unsafe_code)]
    let read = unsafe { GetConsoleMode(handle as _, &mut mode) };
    assert_ne!(read, 0, "the handle is no console");
    mode
}

fn set(handle: std::os::windows::io::RawHandle, mode: CONSOLE_MODE) {
    // SAFETY: as in `mode`
    #[allow(unsafe_code)]
    let set = unsafe { SetConsoleMode(handle as _, mode) };
    assert_ne!(set, 0, "the console refused mode {mode:#x}");
}

#[test]
fn the_console_modes_a_killed_player_left_are_put_back() {
    // a test run over a pipe has no console of its own, and a run that has
    // one keeps it: the call fails then, and the opens below decide
    // SAFETY: no arguments
    #[allow(unsafe_code)]
    let _ = unsafe { AllocConsole() };
    let open = |name| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name)
            .unwrap_or_else(|err| panic!("no console to open {name} on: {err}"))
    };
    let input = open("CONIN$");
    let output = open("CONOUT$");
    // SAFETY: both handles stay open for the rest of the test
    #[allow(unsafe_code)]
    let harness = unsafe {
        let harness = (
            GetStdHandle(STD_INPUT_HANDLE),
            GetStdHandle(STD_OUTPUT_HANDLE),
        );
        assert_ne!(
            SetStdHandle(STD_INPUT_HANDLE, input.as_raw_handle() as _),
            0
        );
        assert_ne!(
            SetStdHandle(STD_OUTPUT_HANDLE, output.as_raw_handle() as _),
            0
        );
        harness
    };
    let lent_input = mode(input.as_raw_handle()) | ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT;
    let lent_output = mode(output.as_raw_handle()) | ENABLE_PROCESSED_OUTPUT;
    set(input.as_raw_handle(), lent_input);
    set(output.as_raw_handle(), lent_output);

    let before = TtySnapshot::take().expect("a console to read the modes of");
    // what a player in raw mode with its own output processing leaves
    set(
        input.as_raw_handle(),
        lent_input & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT),
    );
    set(
        output.as_raw_handle(),
        lent_output ^ ENABLE_VIRTUAL_TERMINAL_PROCESSING,
    );
    assert_ne!(mode(input.as_raw_handle()), lent_input);
    assert_ne!(mode(output.as_raw_handle()), lent_output);

    before.put_back();
    let restored = (mode(input.as_raw_handle()), mode(output.as_raw_handle()));
    // the harness reports through the handles it started with
    // SAFETY: the handles are the ones this process started with
    #[allow(unsafe_code)]
    unsafe {
        SetStdHandle(STD_INPUT_HANDLE, harness.0);
        SetStdHandle(STD_OUTPUT_HANDLE, harness.1);
    }
    assert_eq!(restored, (lent_input, lent_output));
}
