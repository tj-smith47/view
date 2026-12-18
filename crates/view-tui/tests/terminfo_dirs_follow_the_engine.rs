//! A key reaches nvim through view under the name the engine gives it,
//! whichever directory holds the terminal's entry. Each directory either
//! side might search gets an entry of its own in a private mount namespace,
//! and nvim's names for the entry's keys are compared with view's under the
//! same engine: the `nvim` on `PATH`, a wrapper script that runs it, and
//! each engine `VIEW_TERMINFO_ENGINES` lists.
//!
//! A host with no `nvim` or no private mount namespace says so and passes,
//! and fails instead where [`REQUIRE`] is set.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Set in the namespace's child to the engine it compares under.
const CHILD: &str = "VIEW_TERMINFO_DIRS_ENGINE";

/// A name no database holds and no family nvim knows, so where no
/// directory holds the entry both sides fall back to nvim's ANSI entry.
const TERM: &str = "rv-viewdirs";

/// Set on a host that runs this test, where a skip would hide it never
/// running.
const REQUIRE: &str = "VIEW_TERMINFO_TEST_REQUIRE";

/// Shift-F1 and Shift-F3 as xterm sends them: `<F13>` and `<F15>` through
/// xterm's entry, `<S-F1>` and `<S-F3>` without it.
const RUNS: [&[u8]; 2] = [b"\x1b[1;2P", b"\x1b[1;2R"];

/// unibilium's own list, which holds the Linux release build's.
const DIRS: [&str; 6] = [
    "/etc/terminfo",
    "/lib/terminfo",
    "/usr/share/terminfo",
    "/usr/lib/terminfo",
    "/usr/local/share/terminfo",
    "/usr/local/lib/terminfo",
];

#[test]
fn keys_are_named_from_the_directories_the_engine_searches() {
    if let Some(engine) = std::env::var_os(CHILD) {
        return child(Path::new(&engine));
    }
    let Some(nvim) = on_path("nvim") else {
        return skip("no nvim on PATH");
    };
    let isolated = Command::new("unshare")
        .args(["-rm", "true"])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if !isolated {
        return skip("this host gives no private mount namespace (unshare -rm)");
    }
    let scratch = view_test_support::ScratchDir::for_sockets("terminfo-dirs").unwrap();
    let wrapper = scratch.join("nvim");
    std::fs::write(
        &wrapper,
        format!("#!/bin/sh\nexec \"{}\" \"$@\"\n", nvim.display()),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut engines = vec![nvim, wrapper];
    if let Some(listed) = std::env::var_os("VIEW_TERMINFO_ENGINES") {
        engines.extend(std::env::split_paths(&listed));
    }
    // Homebrew's ncurses directory, which a Homebrew build searches first
    let mut dirs: Vec<PathBuf> = DIRS.iter().map(PathBuf::from).collect();
    for engine in &engines {
        for dir in std::fs::canonicalize(engine).unwrap().ancestors() {
            let ncurses = dir.join("opt/ncurses/share/terminfo");
            if ncurses.is_dir() && !dirs.contains(&ncurses) {
                dirs.push(ncurses);
            }
        }
    }
    let entry =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/terminfo/x/xterm-256color");
    let mut compared = 0;
    let mut wrong = Vec::new();
    for dir in &dirs {
        let Some(mount) = mount_point(dir, &engines) else {
            eprintln!(
                "skipped {}: every mount point would hide something the namespace runs",
                dir.display()
            );
            continue;
        };
        for engine in &engines {
            let (nvim, view) = compare_in_namespace(&mount, dir, &entry, engine);
            compared += 1;
            eprintln!(
                "{} {}: nvim {nvim} view {view}",
                engine.display(),
                dir.display()
            );
            if nvim != view {
                wrong.push(format!(
                    "{} under {}: nvim {nvim}, view {view}",
                    dir.display(),
                    engine.display()
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(compared >= 2 * 3, "{compared}");
}

/// Says why the test cannot run here, and fails where [`REQUIRE`] is set.
fn skip(missing: &str) {
    assert!(
        std::env::var_os(REQUIRE).is_none(),
        "{missing}, and {REQUIRE} says this host runs this test"
    );
    eprintln!("skipped: {missing}");
}

/// nvim's names and view's under `engine`, with the entry at `dir` alone,
/// on a tmpfs over `mount` that only the child sees.
fn compare_in_namespace(mount: &Path, dir: &Path, entry: &Path, engine: &Path) -> (String, String) {
    let script = "mount -t tmpfs tmpfs \"$1\" && mkdir -p \"$2/r\" && \
                  cp \"$3\" \"$2/r/$4\" && shift 4 && exec \"$@\"";
    let out = Command::new("unshare")
        .args(["-rm", "sh", "-c", script, "sh"])
        .arg(mount)
        .arg(dir)
        .arg(entry)
        .arg(TERM)
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "keys_are_named_from_the_directories_the_engine_searches",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, engine)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let line = |tag: &str| {
        text.lines()
            .find_map(|line| line.split_once(tag))
            .map(|(_, names)| names.to_owned())
    };
    match (line("NVIM "), line("VIEW ")) {
        (Some(nvim), Some(view)) => (nvim, view),
        _ => panic!(
            "{} under {}: no answer\n{text}\n{}",
            dir.display(),
            engine.display(),
            String::from_utf8_lossy(&out.stderr)
        ),
    }
}

/// The directory a tmpfs goes over so that `dir` can be made in it: `dir`
/// itself, or its deepest existing ancestor where nothing the namespace
/// runs lives under it: an engine, the shell and tools that place the
/// entry, this test, or a library any of them loads.
fn mount_point(dir: &Path, engines: &[PathBuf]) -> Option<PathBuf> {
    let mount = dir.ancestors().find(|dir| dir.is_dir())?;
    if mount == dir {
        return Some(mount.to_path_buf());
    }
    let mount = std::fs::canonicalize(mount).ok()?;
    mount.parent()?;
    let tools = ["sh", "mkdir", "cp", "unshare"].map(on_path);
    let runs = engines
        .iter()
        .cloned()
        .map(Some)
        .chain(tools)
        .chain([std::env::current_exe().ok()]);
    for binary in runs {
        let binary = std::fs::canonicalize(binary?).ok()?;
        let libraries = Command::new("ldd").arg(&binary).output().ok()?;
        let loads = String::from_utf8_lossy(&libraries.stdout).into_owned();
        let shadowed = binary.starts_with(&mount)
            || loads
                .split_whitespace()
                .filter_map(|word| std::fs::canonicalize(word).ok())
                .any(|library| library.starts_with(&mount));
        if shadowed {
            return None;
        }
    }
    Some(mount)
}

fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

/// In the namespace: nvim's names under `engine`, then view's.
fn child(engine: &Path) {
    let home = view_test_support::ScratchDir::for_sockets("terminfo-dirs-home").unwrap();
    println!("NVIM {:?}", nvim_names(engine, &home));
    let (_master, _slave) = common::stdin_pty();
    // SAFETY: this process runs only this test, which sets these before
    // any thread it starts reads the environment
    #[allow(unsafe_code, clippy::disallowed_methods)]
    unsafe {
        std::env::set_var("TERM", TERM);
        std::env::set_var("HOME", home.path());
        std::env::remove_var("TERMINFO");
        std::env::remove_var("TERMINFO_DIRS");
    }
    view_tui::search_terminfo_as(engine);
    let _terminal = view_tui::terminal::TerminalGuard::enter_bare().unwrap();
    let view: Vec<Vec<String>> = RUNS
        .iter()
        .map(|run| view_tui::keys::encode_residue_bytes(run, &[]))
        .collect();
    println!("VIEW {view:?}");
}

/// The keys nvim reads each of [`RUNS`] as, from a bare nvim on a pty.
fn nvim_names(engine: &Path, home: &Path) -> Vec<Vec<String>> {
    let ready = home.join("ready");
    let out = home.join("out");
    // `out` is renamed into place: the wait below reads it once it exists
    let probe = format!(
        "lua vim.api.nvim_create_autocmd('UIEnter', {{ once = true, callback = function() \
         vim.schedule(function() vim.fn.writefile({{}}, '{ready}') \
         local runs, keys = {{}}, {{}} \
         while #runs < {count} do local key = vim.fn.keytrans(vim.fn.getcharstr()) \
         if key == '<C-]>' then table.insert(runs, table.concat(keys, ' ')) keys = {{}} \
         else table.insert(keys, key) end end \
         vim.fn.writefile(runs, '{out}.part') vim.fn.rename('{out}.part', '{out}') \
         vim.cmd('qa!') end) end }})",
        ready = ready.display(),
        out = out.display(),
        count = RUNS.len(),
    );
    let master =
        rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
            .unwrap();
    rustix::pty::grantpt(&master).unwrap();
    rustix::pty::unlockpt(&master).unwrap();
    let name = rustix::pty::ptsname(&master, Vec::new()).unwrap();
    let slave = std::fs::File::options()
        .read(true)
        .write(true)
        .open(name.to_str().unwrap())
        .unwrap();
    let size = rustix::termios::Winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    rustix::termios::tcsetwinsize(&slave, size).unwrap();
    let nvim = Command::new(engine)
        .args(["-u", "NONE", "-i", "NONE", "-n", "-c", &probe])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("TERM", TERM)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .env("XDG_DATA_HOME", home)
        .env("XDG_STATE_HOME", home)
        .env("XDG_CACHE_HOME", home)
        .env("XDG_RUNTIME_DIR", home)
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave)
        .spawn()
        .unwrap();
    let mut nvim = view_test_support::reap::ChildGuard::new(nvim, "nvim");
    let mut screen = std::fs::File::from(master.try_clone().unwrap());
    // nvim stops drawing on a full pty, so its screen is read and dropped
    std::thread::spawn(move || {
        let mut sink = [0; 4096];
        while screen.read(&mut sink).is_ok_and(|read| read > 0) {}
    });
    let wait = |path: &Path| {
        let until = Instant::now() + view_test_support::host_deadline(Duration::from_secs(10));
        while !path.exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        path.exists()
    };
    // A mark that never comes is reported as such: an empty answer would
    // read as nvim naming nothing, which is what a mismatch looks like
    let entered = wait(&ready);
    if entered {
        for run in RUNS {
            rustix::io::write(&master, run).unwrap();
            rustix::io::write(&master, b"\x1d").unwrap();
        }
    }
    let answered = entered && wait(&out);
    let _ = nvim.child().kill();
    assert!(
        entered,
        "{} gave no UIEnter within the deadline",
        engine.display()
    );
    assert!(
        answered,
        "{} read no keys within the deadline",
        engine.display()
    );
    let names = std::fs::read_to_string(&out)
        .unwrap()
        .lines()
        .map(|run| run.split_whitespace().map(str::to_owned).collect())
        .collect();
    let _ = nvim.child().wait();
    names
}
