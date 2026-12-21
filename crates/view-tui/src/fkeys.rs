//! The keys the session's terminal type names, read the way nvim's own
//! terminal UI reads them: from the terminfo entry for `TERM`, or from
//! nvim's built-in entry for the terminal's family when the database has
//! none.
//!
//! nvim names a key sequence that equals one of the entry's key strings
//! after that capability, ahead of any modifier the sequence's parameters
//! spell (`tui/termkey`'s terminfo driver runs before its CSI driver).
//! Under `xterm-256color` Shift-F1 (`\x1b[1;2P`) is `<F13>`, and under
//! `rxvt-unicode` Shift-Home (`\x1b[7$`) is `<S-Home>`. A mapping a person
//! wrote for either fires on it only if view types that name too.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crossterm::event::{KeyCode, KeyModifiers};

#[cfg(unix)]
mod engine;

/// What one of an entry's key strings stands for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Sym {
    /// A key crossterm has a code for.
    Code(KeyCode),
    /// A key nvim names that crossterm has no code for.
    Named(&'static str),
    /// Suspend, which nvim's input layer types as `<C-Z>` whatever the
    /// modifiers (`forward_modified_utf8`).
    Suspend,
    /// Begin and Clear: termkey names them, nvim has no key of that name,
    /// and the sequence types nothing.
    Unnamed,
}

/// One key an entry names, with the modifiers its capability carries
/// (`kcbt` is Shift+Tab, `kHOM` Shift+Home).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TermKey {
    pub(crate) sym: Sym,
    pub(crate) mods: KeyModifiers,
}

/// The key strings of one terminal type, each with the key it names.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct FunctionKeys {
    keys: Vec<(Vec<u8>, TermKey)>,
}

/// What [`FunctionKeys::lookup`] finds at the front of a byte run.
#[derive(Debug, PartialEq)]
pub(crate) enum Lookup {
    /// The run opens with `len` bytes that are `key`.
    Key { len: usize, key: TermKey },
    /// The run is a strict prefix of a key's string, so the read that
    /// completes it decides what it is.
    Partial,
}

/// nvim reads no function key past this one (`kTerminfoFuncKeyMax`).
const LAST_KEY: u8 = 63;

/// unibilium refuses an entry larger than this (`MAX_BUF`), and nvim then
/// uses its built-in entry.
const MAX_ENTRY: usize = 4096;

static INSTALLED: OnceLock<FunctionKeys> = OnceLock::new();
static NONE: FunctionKeys = FunctionKeys { keys: Vec::new() };

/// Reads the table for this process's `TERM`, once. Called as the terminal
/// is entered, so the first keystroke never waits on the file read.
///
/// nvim's Windows build names the console `vtpcon` when `TERM` is unset
/// (`os_tty_guess_term`), and reads the same entries otherwise.
pub(crate) fn install_from_env(erase: Option<u8>) {
    INSTALLED.get_or_init(|| {
        FunctionKeys::for_term_with_erase(
            term_or_console(std::env::var("TERM").ok()).as_deref(),
            &SearchPath::from_env(|name| std::env::var_os(name)),
            erase,
        )
    });
}

/// The terminal nvim reads keys for: `TERM`, or on Windows the console
/// when `TERM` is unset.
fn term_or_console(term: Option<String>) -> Option<String> {
    if cfg!(windows) {
        term.or_else(|| Some(String::from("vtpcon")))
    } else {
        term
    }
}

/// The table [`install_from_env`] read, or an empty one before it ran.
pub(crate) fn installed() -> &'static FunctionKeys {
    INSTALLED.get().unwrap_or(&NONE)
}

/// The key capabilities nvim's terminfo driver loads, in its own order
/// (`driver-ti.c`'s `funcs`, sorted by name): the standard string index,
/// the index of the shifted form where nvim reads one, and the key.
const KEY_CAPS: [(usize, Option<usize>, Sym, KeyModifiers); 16] = [
    (55, None, Sym::Code(KeyCode::Backspace), KeyModifiers::NONE),
    (158, Some(186), Sym::Unnamed, KeyModifiers::NONE),
    (148, None, Sym::Code(KeyCode::Tab), KeyModifiers::SHIFT),
    (57, None, Sym::Unnamed, KeyModifiers::NONE),
    (
        59,
        Some(191),
        Sym::Code(KeyCode::Delete),
        KeyModifiers::NONE,
    ),
    (164, Some(194), Sym::Code(KeyCode::End), KeyModifiers::NONE),
    (167, Some(197), Sym::Named("Find"), KeyModifiers::NONE),
    (76, Some(199), Sym::Code(KeyCode::Home), KeyModifiers::NONE),
    (
        77,
        Some(200),
        Sym::Code(KeyCode::Insert),
        KeyModifiers::NONE,
    ),
    (79, Some(201), Sym::Code(KeyCode::Left), KeyModifiers::NONE),
    (81, None, Sym::Code(KeyCode::PageDown), KeyModifiers::NONE),
    (82, None, Sym::Code(KeyCode::PageUp), KeyModifiers::NONE),
    (83, Some(210), Sym::Code(KeyCode::Right), KeyModifiers::NONE),
    (193, None, Sym::Named("Select"), KeyModifiers::NONE),
    (184, Some(213), Sym::Suspend, KeyModifiers::NONE),
    (185, Some(214), Sym::Named("Undo"), KeyModifiers::NONE),
];

const BACKSPACE: usize = 55;
const DELETE: usize = 59;
const DEL: u8 = 0x7f;
const CTRL_H: u8 = 0x08;

/// An entry's key strings by standard string index, absent ones `None`.
type Strings = Vec<Option<Vec<u8>>>;

/// A built-in entry's key strings, each at its standard string index.
type KeyStrings = &'static [(usize, &'static [u8])];

impl FunctionKeys {
    /// The table nvim's terminal UI builds for `term`: the database entry
    /// `path` finds, else the built-in entry for its family.
    #[cfg(test)]
    pub(crate) fn for_term(term: Option<&str>, path: &SearchPath) -> Self {
        Self::for_term_with_erase(term, path, None)
    }

    /// `for_term` with the tty's erase character, which
    /// nvim reads as Backspace whatever the entry says, and which moves
    /// Delete off a `kdch1` that equals it (`tui_tk_ti_getstr`).
    pub(crate) fn for_term_with_erase(
        term: Option<&str>,
        path: &SearchPath,
        erase: Option<u8>,
    ) -> Self {
        let strings = term
            .and_then(|term| database_strings(term, path))
            .unwrap_or_else(|| builtin_strings(term));
        Self::from_strings(strings, erase.filter(|&byte| byte != 0))
    }

    /// The compiled entry for `term` the search of `dirs` alone finds.
    #[cfg(all(test, unix))]
    pub(crate) fn from_database(term: &str, dirs: &[PathBuf]) -> Option<Self> {
        database_strings(term, &SearchPath::dirs(dirs.to_vec()))
            .map(|strings| Self::from_strings(strings, None))
    }

    /// nvim's built-in entry for the family `term` belongs to
    /// (`terminfo_from_builtin`), which it uses when the database has no
    /// entry. A terminal of no family nvim knows gets nvim's ANSI entry.
    #[cfg(test)]
    pub(crate) fn builtin(term: Option<&str>) -> Self {
        Self::from_strings(builtin_strings(term), None)
    }

    /// The trie nvim's terminfo driver builds: the key capabilities in its
    /// order, each followed by its shifted form, then `kf1` onward until the
    /// first one absent. A string equal to, or a prefix of, one already
    /// loaded is dropped, as the trie drops it. One extending a loaded
    /// string is dropped too, where nvim's trie aborts the process.
    fn from_strings(mut strings: Strings, erase: Option<u8>) -> Self {
        let mut get = |index: usize| strings.get_mut(index).and_then(Option::take);
        let mut table = Self::default();
        for (index, shifted, sym, mods) in KEY_CAPS {
            let mut string = get(index);
            if index == BACKSPACE && erase.is_some() {
                string = erase.map(|byte| vec![byte]);
            }
            if index == DELETE && erase.is_some_and(|byte| string.as_deref() == Some(&[byte])) {
                string = Some(vec![if erase == Some(DEL) { CTRL_H } else { DEL }]);
            }
            if !table.insert(string, TermKey { sym, mods }) {
                continue;
            }
            if let Some(shifted) = shifted {
                let mods = mods | KeyModifiers::SHIFT;
                table.insert(get(shifted), TermKey { sym, mods });
            }
        }
        for number in 1..=LAST_KEY {
            let key = TermKey {
                sym: Sym::Code(KeyCode::F(number)),
                mods: KeyModifiers::NONE,
            };
            if !table.insert(get(key_index(number)), key) {
                break;
            }
        }
        table
    }

    /// Adds one key string, and says whether the entry had one.
    fn insert(&mut self, string: Option<Vec<u8>>, key: TermKey) -> bool {
        let Some(string) = string.filter(|string| !string.is_empty()) else {
            return false;
        };
        // a key string opening with a printable byte (the built-in "^Z"
        // for Suspend) would hold every press of that character until the
        // escape timeout, so view reads that character as itself
        if string
            .first()
            .is_some_and(|byte| (0x20..0x7f).contains(byte))
        {
            return true;
        }
        if !self
            .keys
            .iter()
            .any(|(held, _)| held.starts_with(&string) || string.starts_with(held))
        {
            self.keys.push((string, key));
        }
        true
    }

    /// The key `run` opens with, or whether it is cut inside one.
    pub(crate) fn lookup(&self, run: &[u8]) -> Option<Lookup> {
        if let Some((string, key)) = self.keys.iter().find(|(string, _)| run.starts_with(string)) {
            return Some(Lookup::Key {
                len: string.len(),
                key: *key,
            });
        }
        self.keys
            .iter()
            .any(|(string, _)| string.starts_with(run))
            .then_some(Lookup::Partial)
    }
}

/// Where unibilium, the terminfo reader nvim is built with, looks for an
/// entry (`unibi_from_term`).
#[derive(Debug, Default, PartialEq)]
pub(crate) struct SearchPath {
    /// `$TERMINFO`, read first and passed over whatever it holds.
    terminfo: Option<PathBuf>,
    /// `~/.terminfo`, then `$TERMINFO_DIRS` or unibilium's own list, read
    /// in order until one holds the entry. One holding an entry unibilium
    /// refuses ends the search.
    dirs: Vec<PathBuf>,
}

impl SearchPath {
    /// A search of `dirs` alone.
    #[cfg(test)]
    pub(crate) fn dirs(dirs: Vec<PathBuf>) -> Self {
        Self {
            terminfo: None,
            dirs,
        }
    }

    /// The search unibilium makes under `env`. unibilium writes `/` and the
    /// rest of the path behind `$TERMINFO` and `$HOME` as they are, so an
    /// empty one is the filesystem root.
    pub(crate) fn from_env(env: impl Fn(&str) -> Option<OsString>) -> Self {
        let rooted = |dir: OsString| {
            if dir.is_empty() {
                PathBuf::from("/")
            } else {
                PathBuf::from(dir)
            }
        };
        let terminfo = env("TERMINFO").map(rooted);
        let mut dirs: Vec<PathBuf> = env("HOME")
            .map(|home| rooted(home).join(".terminfo"))
            .into_iter()
            .collect();
        let listed = env("TERMINFO_DIRS").unwrap_or_else(|| {
            ENGINE_DIRS
                .get()
                .cloned()
                .unwrap_or_else(|| RELEASE_DIRS.into())
        });
        dirs.extend(split_terminfo_dirs(&listed));
        Self { terminfo, dirs }
    }
}

/// The folders a `TERMINFO_DIRS` list names, as the key reader searches
/// them: split on `:` on every platform, the way nvim's terminfo reader
/// unibilium splits it, with empty members left out. On Windows
/// `C:\terminfo` is the folder `C` and the folder `\terminfo` on the
/// current drive.
pub fn split_terminfo_dirs(list: &std::ffi::OsStr) -> impl Iterator<Item = PathBuf> + '_ {
    #[cfg(unix)]
    let dirs = std::env::split_paths(list);
    #[cfg(not(unix))]
    let dirs = list
        .to_string_lossy()
        .split(':')
        .map(PathBuf::from)
        .collect::<Vec<_>>()
        .into_iter();
    dirs.filter(|dir| !dir.as_os_str().is_empty())
}

/// The list each release build of nvim carries, for an editor whose own
/// list view cannot read: the Linux build's from the ncurses it was built
/// against, the macOS build's unibilium's own, and none on Windows, where
/// unibilium is built without one.
const RELEASE_DIRS: &str = if cfg!(windows) {
    ""
} else if cfg!(target_vendor = "apple") {
    "/etc/terminfo:/lib/terminfo:/usr/share/terminfo:\
     /usr/lib/terminfo:/usr/local/share/terminfo:/usr/local/lib/terminfo"
} else {
    "/etc/terminfo:/lib/terminfo:/usr/share/terminfo"
};

/// The list the editor view runs was built with, named before the terminal
/// is entered.
static ENGINE_DIRS: OnceLock<OsString> = OnceLock::new();

/// Names keys from the terminfo directories `engine`, the editor view runs,
/// searches when `$TERMINFO_DIRS` is unset: the list its binary or its
/// unibilium library carries, or the release build's. Takes effect only
/// ahead of the terminal being entered, where the table is read.
pub fn search_terminfo_as(engine: &Path) {
    // a second call names the same editor and the first answer stands
    let _ = ENGINE_DIRS.set(engine_dirs(engine));
}

fn engine_dirs(engine: &Path) -> OsString {
    #[cfg(unix)]
    let read = engine::dirs_of(engine);
    #[cfg(not(unix))]
    let read = {
        let _ = engine;
        None::<OsString>
    };
    read.unwrap_or_else(|| RELEASE_DIRS.into())
}

/// What one path of the search holds.
enum Found {
    Entry(Strings),
    /// Nothing there, or nothing this process may open: the search goes on.
    Missing,
    /// No entry unibilium accepts.
    Refused,
}

/// The compiled entry for `term` the search finds, or `None` where nvim
/// falls back to its built-in entry.
fn database_strings(term: &str, path: &SearchPath) -> Option<Strings> {
    let first = *term.as_bytes().first()?;
    if first == b'.' || term.contains(['/', '\\']) {
        return None;
    }
    // the letter directory, and the hex one only where the letter path
    // does not exist (macOS's layout)
    let in_dir = |dir: &Path| match read_entry(&dir.join(char::from(first).to_string()).join(term))
    {
        (Found::Missing, std::io::ErrorKind::NotFound) => {
            read_entry(&dir.join(format!("{first:02x}")).join(term)).0
        }
        (read, _) => read,
    };
    if let Some(Found::Entry(strings)) = path.terminfo.as_deref().map(in_dir) {
        return Some(strings);
    }
    for dir in &path.dirs {
        match in_dir(dir) {
            Found::Entry(strings) => return Some(strings),
            Found::Missing => {}
            Found::Refused => return None,
        }
    }
    None
}

/// The entry at `path`, read as unibilium reads one: its first
/// [`MAX_ENTRY`] bytes, and on Windows those the C runtime's text mode
/// hands it. Anything at the path but a file is refused unread, since
/// opening a FIFO waits for a writer.
fn read_entry(path: &Path) -> (Found, std::io::ErrorKind) {
    let missing = |error: std::io::Error| match error.kind() {
        kind @ (std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied) => {
            (Found::Missing, kind)
        }
        kind => (Found::Refused, kind),
    };
    // Windows refuses to open a directory, which unibilium passes over as
    // a file it may not read
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) if cfg!(windows) => return (Found::Missing, std::io::ErrorKind::PermissionDenied),
        Ok(_) => return (Found::Refused, std::io::ErrorKind::Other),
        Err(error) => return missing(error),
    }
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) => return missing(error),
    };
    let mut entry = Vec::new();
    // text mode reads at most two bytes for each one it hands over
    let raw_limit = if cfg!(windows) {
        2 * MAX_ENTRY
    } else {
        MAX_ENTRY
    };
    if let Err(error) = file.take(raw_limit as u64).read_to_end(&mut entry) {
        return missing(error);
    }
    if cfg!(windows) {
        entry = text_mode(&entry);
        entry.truncate(MAX_ENTRY);
    }
    match parse(&entry) {
        Some(strings) => (Found::Entry(strings), std::io::ErrorKind::Other),
        None => (Found::Refused, std::io::ErrorKind::Other),
    }
}

/// The bytes a C runtime text-mode read hands a program, as unibilium
/// opens an entry without `O_BINARY`: everything before the first Ctrl+Z,
/// with each CR LF read as LF. Most compiled entries hold a `0x1a`, so
/// nvim's Windows build falls back to its built-in entry for them.
fn text_mode(raw: &[u8]) -> Vec<u8> {
    let end = raw
        .iter()
        .position(|&byte| byte == 0x1a)
        .unwrap_or(raw.len());
    let raw = &raw[..end];
    raw.iter()
        .enumerate()
        .filter(|&(at, &byte)| !(byte == b'\r' && raw.get(at + 1) == Some(&b'\n')))
        .map(|(_, &byte)| byte)
        .collect()
}

/// The legacy and the 32-bit-number magic of a compiled entry.
const MAGIC_16: u16 = 0o432;
const MAGIC_32: u16 = 0o1036;
const HEADER_LEN: usize = 12;
const EXT_HEADER_LEN: usize = 10;

/// `kf1` to `kf63` as standard string capability indices: `kf0`, `kf1`,
/// `kf10`, `kf2` ... `kf9` are 65 to 75, and `kf11` onward start at 216.
fn key_index(number: u8) -> usize {
    match number {
        1 => 66,
        10 => 67,
        2..=9 => 68 + usize::from(number - 2),
        _ => 216 + usize::from(number) - 11,
    }
}

/// The standard strings of a compiled terminfo entry, or `None` for bytes
/// unibilium refuses (`unibi_from_mem`). An offset outside the string table
/// is an absent string, and the table's last byte ends a string whether or
/// not it is a NUL.
fn parse(entry: &[u8]) -> Option<Strings> {
    let word = |at: usize| -> Option<u16> {
        let bytes = entry.get(at..at + 2)?;
        Some(u16::from_le_bytes([bytes[0], bytes[1]]))
    };
    let offset = |at: usize| word(at).map(|word| i16::from_le_bytes(word.to_le_bytes()));
    let number_width = match word(0)? {
        MAGIC_16 => 2,
        MAGIC_32 => 4,
        _ => return None,
    };
    let count = |at: usize| word(at).map(usize::from);
    let (names, bools, numbers, strings, table_len) =
        (count(2)?, count(4)?, count(6)?, count(8)?, count(10)?);
    let pad = |at: usize, odd: usize| at + usize::from(odd % 2 == 1 && at < entry.len());
    let offsets_at = pad(HEADER_LEN + names + bools, names + bools) + numbers * number_width;
    let table_at = offsets_at + strings * 2;
    let table = entry.get(table_at..table_at + table_len)?;
    let parsed = (0..strings)
        .map(|index| {
            let start = usize::try_from(offset(offsets_at + index * 2)?)
                .ok()
                .filter(|&start| start < table_len);
            Some(start.map(|start| {
                let rest = &table[start..table_len - 1];
                let end = rest
                    .iter()
                    .position(|&byte| byte == 0)
                    .unwrap_or(rest.len());
                rest[..end].to_vec()
            }))
        })
        .collect::<Option<Strings>>()?;
    extended_section_fits(entry, pad(table_at + table_len, table_len), number_width)
        .then_some(parsed)
}

/// Whether the extended section from `at` on, if the entry has one,
/// holds what its header says it does, which unibilium refuses the whole
/// entry over.
fn extended_section_fits(entry: &[u8], at: usize, number_width: usize) -> bool {
    let Some(header) = entry.get(at..at + EXT_HEADER_LEN) else {
        return true;
    };
    let field = |index: usize| {
        usize::from(u16::from_le_bytes([
            header[index * 2],
            header[index * 2 + 1],
        ]))
    };
    let (bools, numbers, strings, table_len) = (field(0), field(1), field(2), field(4));
    if [0, 1, 2, 3, 4]
        .into_iter()
        .any(|index| field(index) > 0x7fff)
    {
        return true;
    }
    let names = bools + numbers + strings;
    let offsets_at = at + EXT_HEADER_LEN + bools + bools % 2 + numbers * number_width;
    let table_at = offsets_at + strings * 2 + names * 2;
    let Some(table) = entry.get(table_at..table_at + table_len) else {
        return false;
    };
    let offset = |at: usize| i16::from_le_bytes([entry[at], entry[at + 1]]);
    let (mut sum, mut max) = (0, 0);
    for index in 0..strings {
        let Some(start) = usize::try_from(offset(offsets_at + index * 2))
            .ok()
            .filter(|&start| start < table_len)
        else {
            continue;
        };
        let end = table[start..]
            .iter()
            .position(|&byte| byte == 0)
            .map_or(table_len, |at| start + at + 1);
        sum += end - start;
        max = max.max(end);
    }
    let names_len = table_len.saturating_sub(sum);
    max == sum
        && (0..names).all(|index| {
            usize::try_from(offset(offsets_at + (strings + index) * 2))
                .is_ok_and(|start| start < names_len)
        })
}

/// The standard strings of nvim's built-in entry for `term`'s family.
fn builtin_strings(term: Option<&str>) -> Strings {
    let Some(term) = term else {
        return Strings::new();
    };
    let family = |name: &str| {
        term.strip_prefix(name)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '.']))
    };
    let (fkeys, keys): (Vec<Vec<u8>>, KeyStrings) = if term == "ghostty" || term == "xterm-ghostty"
    {
        (xterm_layout(LAST_KEY), &GHOSTTY_KEYS)
    } else if family("xterm") {
        (xterm_layout(LAST_KEY), &XTERM_KEYS)
    } else if family("screen") {
        (xterm_layout(12), &SCREEN_KEYS)
    } else if family("tmux") {
        (xterm_layout(LAST_KEY), &TMUX_KEYS)
    } else if family("rxvt") {
        (rxvt_layout(), &RXVT_KEYS)
    } else if family("putty") {
        (vt220_layout(), &PUTTY_KEYS)
    } else if family("linux") {
        (linux_layout(), &LINUX_KEYS)
    } else if family("interix") {
        (interix_layout(), &INTERIX_KEYS)
    } else if ["iterm", "iterm2", "iTerm.app", "iTerm2.app"]
        .into_iter()
        .any(family)
    {
        (xterm_layout(24), &ITERM_KEYS)
    } else if family("st") {
        (xterm_layout(LAST_KEY), &ST_KEYS)
    } else if family("gnome") || family("vte") {
        (xterm_layout(LAST_KEY), &VTE_KEYS)
    } else if family("cygwin") {
        (linux_layout(), &CYGWIN_KEYS)
    } else if family("win32con") {
        (console_layout(false), &WIN32CON_KEYS)
    } else if family("conemu") || family("vtpcon") {
        (console_layout(true), &CONSOLE_KEYS)
    } else {
        (Vec::new(), &ANSI_KEYS)
    };
    let mut strings: Strings = vec![None; key_index(LAST_KEY) + 1];
    for &(index, string) in keys {
        strings[index] = Some(string.to_vec());
    }
    for (number, string) in (1..=LAST_KEY).zip(fkeys) {
        strings[key_index(number)] = Some(string);
    }
    strings
}

/// xterm's codes for F5 to F12 in `CSI code ~`.
const XTERM_TILDE: [u8; 8] = [15, 17, 18, 19, 20, 21, 23, 24];

/// xterm's layout: F1 to F12, then F1 to F12 again under Shift, Ctrl,
/// Ctrl+Shift, Alt and Alt+Shift, each a modifier parameter of `1;m` on
/// SS3's letter or after the tilde code.
fn xterm_layout(count: u8) -> Vec<Vec<u8>> {
    let key = |n: usize, modifier: Option<u8>| -> Vec<u8> {
        match (n, modifier) {
            (0..=3, None) => vec![0x1b, b'O', b"PQRS"[n]],
            (0..=3, Some(m)) => format!("\x1b[1;{m}{}", char::from(b"PQRS"[n])).into_bytes(),
            (_, None) => format!("\x1b[{}~", XTERM_TILDE[n - 4]).into_bytes(),
            (_, Some(m)) => format!("\x1b[{};{m}~", XTERM_TILDE[n - 4]).into_bytes(),
        }
    };
    [None, Some(2), Some(5), Some(6), Some(3), Some(4)]
        .into_iter()
        .flat_map(|modifier| (0..12).map(move |n| key(n, modifier)))
        .take(usize::from(count))
        .collect()
}

/// The VT220's codes for F1 to F20 in `CSI code ~`.
const VT220_TILDE: [u8; 20] = [
    11, 12, 13, 14, 15, 17, 18, 19, 20, 21, 23, 24, 25, 26, 28, 29, 31, 32, 33, 34,
];

fn vt220_layout() -> Vec<Vec<u8>> {
    VT220_TILDE
        .iter()
        .map(|code| format!("\x1b[{code}~").into_bytes())
        .collect()
}

/// The Linux console's: F1 to F5 as `CSI [ letter`, then the VT220's.
fn linux_layout() -> Vec<Vec<u8>> {
    (b'A'..=b'E')
        .map(|letter| vec![0x1b, b'[', b'[', letter])
        .chain(vt220_layout().into_iter().skip(5))
        .collect()
}

/// rxvt's: the VT220's twenty, then the same codes under Shift (`$`),
/// Ctrl (`^`) and Ctrl+Shift (`@`), as far as nvim's entry lists them.
fn rxvt_layout() -> Vec<Vec<u8>> {
    let mut keys = vt220_layout();
    keys.extend([b"\x1b[23$".to_vec(), b"\x1b[24$".to_vec()]);
    keys.extend(
        VT220_TILDE
            .iter()
            .map(|code| format!("\x1b[{code}^").into_bytes()),
    );
    keys.extend([b"\x1b[23@".to_vec(), b"\x1b[24@".to_vec()]);
    keys
}

/// Interix's: `ESC F` and one character per key, with `l` skipped.
fn interix_layout() -> Vec<Vec<u8>> {
    b"123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
        .iter()
        .map(|&byte| vec![0x1b, b'F', byte])
        .collect()
}

/// The Windows console's: the Linux console's first five, then rxvt's.
/// ConEmu's and the VT console's list Ctrl+Shift+F4 as F40 among them.
fn console_layout(conemu: bool) -> Vec<Vec<u8>> {
    let mut keys = linux_layout();
    keys.truncate(20);
    keys.extend(rxvt_layout().into_iter().skip(20));
    if conemu {
        keys.insert(39, b"\x1b[1;6S".to_vec());
    }
    keys
}

/// The key strings of nvim's built-in entries (`terminfo_builtin.h`) by
/// standard string index, apart from the function keys.
const ANSI_KEYS: [(usize, &[u8]); 6] = [
    (55, b"\x08"),
    (76, b"\x1b[H"),
    (77, b"\x1b[L"),
    (79, b"\x1b[D"),
    (83, b"\x1b[C"),
    (148, b"\x1b[Z"),
];

const GHOSTTY_KEYS: [(usize, &[u8]); 16] = [
    (55, b"\x7f"),
    (59, b"\x1b[3~"),
    (76, b"\x1bOH"),
    (77, b"\x1b[2~"),
    (79, b"\x1bOD"),
    (81, b"\x1b[6~"),
    (82, b"\x1b[5~"),
    (83, b"\x1bOC"),
    (148, b"\x1b[Z"),
    (164, b"\x1bOF"),
    (191, b"\x1b[3;2~"),
    (194, b"\x1b[1;2F"),
    (199, b"\x1b[1;2H"),
    (200, b"\x1b[2;2~"),
    (201, b"\x1b[1;2D"),
    (210, b"\x1b[1;2C"),
];

const INTERIX_KEYS: [(usize, &[u8]); 12] = [
    (55, b"\x08"),
    (59, b"\x7f"),
    (76, b"\x1b[H"),
    (77, b"\x1b[L"),
    (79, b"\x1b[D"),
    (81, b"\x1b[T"),
    (82, b"\x1b[S"),
    (83, b"\x1b[C"),
    (148, b"\x1b[Z"),
    (164, b"\x1b[U"),
    (201, b"\x1bF^"),
    (210, b"\x1bF$"),
];

const ITERM_KEYS: [(usize, &[u8]); 13] = [
    (55, b"\x7f"),
    (59, b"\x1b[3~"),
    (76, b"\x1bOH"),
    (79, b"\x1bOD"),
    (81, b"\x1b[6~"),
    (82, b"\x1b[5~"),
    (83, b"\x1bOC"),
    (148, b"\x1b[Z"),
    (164, b"\x1bOF"),
    (194, b"\x1b[1;2F"),
    (199, b"\x1b[1;2H"),
    (201, b"\x1b[1;2D"),
    (210, b"\x1b[1;2C"),
];

const LINUX_KEYS: [(usize, &[u8]); 11] = [
    (55, b"\x7f"),
    (59, b"\x1b[3~"),
    (76, b"\x1b[1~"),
    (77, b"\x1b[2~"),
    (79, b"\x1b[D"),
    (81, b"\x1b[6~"),
    (82, b"\x1b[5~"),
    (83, b"\x1b[C"),
    (148, b"\x1b^I"),
    (164, b"\x1b[4~"),
    (184, b"^Z"),
];

const PUTTY_KEYS: [(usize, &[u8]); 11] = [
    (55, b"\x7f"),
    (59, b"\x1b[3~"),
    (76, b"\x1b[1~"),
    (77, b"\x1b[2~"),
    (79, b"\x1bOD"),
    (81, b"\x1b[6~"),
    (82, b"\x1b[5~"),
    (83, b"\x1bOC"),
    (148, b"\x1b[Z"),
    (164, b"\x1b[4~"),
    (184, b"^Z"),
];

const RXVT_KEYS: [(usize, &[u8]); 18] = [
    (55, b"\x08"),
    (59, b"\x1b[3~"),
    (76, b"\x1b[7~"),
    (77, b"\x1b[2~"),
    (79, b"\x1b[D"),
    (81, b"\x1b[6~"),
    (82, b"\x1b[5~"),
    (83, b"\x1b[C"),
    (148, b"\x1b[Z"),
    (164, b"\x1b[8~"),
    (167, b"\x1b[1~"),
    (191, b"\x1b[3$"),
    (193, b"\x1b[4~"),
    (194, b"\x1b[8$"),
    (199, b"\x1b[7$"),
    (200, b"\x1b[2$"),
    (201, b"\x1b[d"),
    (210, b"\x1b[c"),
];

const SCREEN_KEYS: [(usize, &[u8]); 10] = [
    (55, b"\x7f"),
    (59, b"\x1b[3~"),
    (76, b"\x1b[1~"),
    (77, b"\x1b[2~"),
    (79, b"\x1bOD"),
    (81, b"\x1b[6~"),
    (82, b"\x1b[5~"),
    (83, b"\x1bOC"),
    (148, b"\x1b[Z"),
    (164, b"\x1b[4~"),
];

const ST_KEYS: [(usize, &[u8]); 16] = [
    (55, b"\x7f"),
    (57, b"\x1b[3;5~"),
    (59, b"\x1b[3~"),
    (76, b"\x1b[1~"),
    (77, b"\x1b[2~"),
    (79, b"\x1bOD"),
    (81, b"\x1b[6~"),
    (82, b"\x1b[5~"),
    (83, b"\x1bOC"),
    (164, b"\x1b[4~"),
    (191, b"\x1b[3;2~"),
    (194, b"\x1b[1;2F"),
    (199, b"\x1b[1;2H"),
    (200, b"\x1b[2;2~"),
    (201, b"\x1b[1;2D"),
    (210, b"\x1b[1;2C"),
];

const TMUX_KEYS: [(usize, &[u8]); 16] = [
    (55, b"\x7f"),
    (59, b"\x1b[3~"),
    (76, b"\x1b[1~"),
    (77, b"\x1b[2~"),
    (79, b"\x1bOD"),
    (81, b"\x1b[6~"),
    (82, b"\x1b[5~"),
    (83, b"\x1bOC"),
    (148, b"\x1b[Z"),
    (164, b"\x1b[4~"),
    (191, b"\x1b[3;2~"),
    (194, b"\x1b[1;2F"),
    (199, b"\x1b[1;2H"),
    (200, b"\x1b[2;2~"),
    (201, b"\x1b[1;2D"),
    (210, b"\x1b[1;2C"),
];

const VTE_KEYS: [(usize, &[u8]); 18] = [
    (55, b"\x7f"),
    (59, b"\x1b[3~"),
    (76, b"\x1bOH"),
    (77, b"\x1b[2~"),
    (79, b"\x1bOD"),
    (81, b"\x1b[6~"),
    (82, b"\x1b[5~"),
    (83, b"\x1bOC"),
    (148, b"\x1b[Z"),
    (164, b"\x1bOF"),
    (167, b"\x1b[1~"),
    (191, b"\x1b[3;2~"),
    (193, b"\x1b[4~"),
    (194, b"\x1b[1;2F"),
    (199, b"\x1b[1;2H"),
    (200, b"\x1b[2;2~"),
    (201, b"\x1b[1;2D"),
    (210, b"\x1b[1;2C"),
];

const XTERM_KEYS: [(usize, &[u8]); 17] = [
    (55, b"\x08"),
    (59, b"\x1b[3~"),
    (76, b"\x1bOH"),
    (77, b"\x1b[2~"),
    (79, b"\x1bOD"),
    (81, b"\x1b[6~"),
    (82, b"\x1b[5~"),
    (83, b"\x1bOC"),
    (148, b"\x1b[Z"),
    (158, b"\x1bOE"),
    (164, b"\x1bOF"),
    (191, b"\x1b[3;2~"),
    (194, b"\x1b[1;2F"),
    (199, b"\x1b[1;2H"),
    (200, b"\x1b[2;2~"),
    (201, b"\x1b[1;2D"),
    (210, b"\x1b[1;2C"),
];

const CYGWIN_KEYS: [(usize, &[u8]); 10] = [
    (55, b"\x08"),
    (59, b"\x1b[3~"),
    (76, b"\x1b[1~"),
    (77, b"\x1b[2~"),
    (79, b"\x1b[D"),
    (81, b"\x1b[6~"),
    (82, b"\x1b[5~"),
    (83, b"\x1b[C"),
    (164, b"\x1b[4~"),
    (184, b"^Z"),
];

const WIN32CON_KEYS: [(usize, &[u8]); 16] = [
    (55, b"\x08"),
    (59, b"\x1b[3~"),
    (76, b"\x1b[1~"),
    (77, b"\x1b[2~"),
    (79, b"\x1b[D"),
    (81, b"\x1b[6~"),
    (82, b"\x1b[5~"),
    (83, b"\x1b[C"),
    (164, b"\x1b[4~"),
    (184, b"^Z"),
    (191, b"\x1b[3;2~"),
    (194, b"\x1b[4;2~"),
    (199, b"\x1b[1;2~"),
    (200, b"\x1b[2;2~"),
    (201, b"\x1b[1;2D"),
    (210, b"\x1b[1;2C"),
];

const CONSOLE_KEYS: [(usize, &[u8]); 17] = [
    (55, b"\x08"),
    (59, b"\x1b[3~"),
    (76, b"\x1b[1~"),
    (77, b"\x1b[2~"),
    (79, b"\x1b[D"),
    (81, b"\x1b[6~"),
    (82, b"\x1b[5~"),
    (83, b"\x1b[C"),
    (148, b"\x1b[Z"),
    (158, b"\x1bOE"),
    (164, b"\x1b[4~"),
    (191, b"\x1b[3;2~"),
    (194, b"\x1b[4;2~"),
    (199, b"\x1b[1;2~"),
    (200, b"\x1b[2;2~"),
    (201, b"\x1b[1;2D"),
    (210, b"\x1b[1;2C"),
];

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[cfg(unix)]
    fn fkey(number: u8) -> TermKey {
        TermKey {
            sym: Sym::Code(KeyCode::F(number)),
            mods: KeyModifiers::NONE,
        }
    }

    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/terminfo")
    }

    /// Two entries `tic` compiled, one in each number width and each under
    /// one directory layout (letter and hex), carrying kitty's F3 strings,
    /// no `kf16`, and a `kf17` nvim never reads. Both hold a `0x1a`, where
    /// a Windows read ends.
    #[cfg(unix)]
    #[test]
    fn a_compiled_entry_names_its_keys_up_to_the_first_one_absent() {
        for term in ["view-fkeys-legacy", "view-fkeys-wide"] {
            let keys = FunctionKeys::from_database(term, &[fixtures()]).expect(term);
            assert_eq!(keys.keys.len(), 15, "{term}");
            assert_eq!(
                keys.lookup(b"\x1bOP"),
                Some(Lookup::Key {
                    len: 3,
                    key: fkey(1)
                })
            );
            assert_eq!(
                keys.lookup(b"\x1b[21~"),
                Some(Lookup::Key {
                    len: 5,
                    key: fkey(10)
                })
            );
            assert_eq!(
                keys.lookup(b"\x1b[13;2~x"),
                Some(Lookup::Key {
                    len: 7,
                    key: fkey(15)
                })
            );
            assert_eq!(
                keys.lookup(b"\x1b[1;2R"),
                None,
                "{term}: kitty's F3 is not xterm's"
            );
            assert_eq!(
                keys.lookup(b"\x1b[15;2~"),
                None,
                "{term}: kf17 follows a gap"
            );
            assert_eq!(keys.lookup(b"\x1b[13;"), Some(Lookup::Partial));
        }
        assert_eq!(
            FunctionKeys::from_database("view-fkeys-absent", &[fixtures()]),
            None
        );
        assert_eq!(
            FunctionKeys::from_database("../terminfo", &[fixtures()]),
            None
        );
    }

    #[test]
    fn a_term_the_database_lacks_falls_back_to_its_family() {
        let none = SearchPath::dirs(Vec::new());
        let tmux = FunctionKeys::for_term(Some("tmux-256color"), &none);
        assert_eq!(tmux, FunctionKeys::builtin(Some("tmux-256color")));
        let function_keys = |term| {
            FunctionKeys::builtin(Some(term))
                .keys
                .iter()
                .filter(|(_, key)| matches!(key.sym, Sym::Code(KeyCode::F(_))))
                .count()
        };
        let counts = [
            "tmux",
            "xterm",
            "screen.xterm",
            "iTerm2.app",
            "rxvt-unicode",
            "interix",
            "linux",
        ]
        .map(function_keys);
        assert_eq!(counts, [63, 63, 12, 24, 44, 60, 20]);
        assert_eq!(
            FunctionKeys::builtin(Some("xtermish")),
            FunctionKeys::builtin(Some("ansi"))
        );
        assert_eq!(FunctionKeys::builtin(None), FunctionKeys::default());
        assert_eq!(
            FunctionKeys::for_term(Some("view-fkeys-wide"), &SearchPath::dirs(vec![fixtures()]))
                .keys
                .len(),
            15
        );
    }

    #[test]
    fn the_windows_console_is_its_own_terminal_when_term_is_unset() {
        assert_eq!(
            term_or_console(None).as_deref(),
            cfg!(windows).then_some("vtpcon")
        );
        assert_eq!(
            term_or_console(Some("xterm".into())).as_deref(),
            Some("xterm")
        );
    }

    #[test]
    fn a_text_mode_read_ends_at_ctrl_z_and_reads_cr_lf_as_lf() {
        assert_eq!(text_mode(b"a\r\nb\rc\x1ad"), b"a\nb\rc");
        assert_eq!(text_mode(b"\r"), b"\r");
        assert_eq!(text_mode(b"\x1a"), b"");
    }

    #[test]
    fn the_search_follows_unibiliums_order() {
        let env = |name: &str| match name {
            "TERMINFO" => Some("/a".into()),
            "HOME" => Some("/h".into()),
            "TERMINFO_DIRS" => Some("/b::/c".into()),
            _ => None,
        };
        let path = SearchPath::from_env(env);
        assert_eq!(path.terminfo, Some(PathBuf::from("/a")));
        assert_eq!(path.dirs, ["/h/.terminfo", "/b", "/c"].map(PathBuf::from));
        assert_eq!(
            SearchPath::from_env(|_| None).dirs,
            split_terminfo_dirs(RELEASE_DIRS.as_ref()).collect::<Vec<_>>()
        );
        let empty = |name: &str| matches!(name, "TERMINFO" | "HOME").then(|| "".into());
        let path = SearchPath::from_env(empty);
        assert_eq!(path.terminfo, Some(PathBuf::from("/")));
        assert_eq!(path.dirs.first(), Some(&PathBuf::from("/.terminfo")));
    }

    #[cfg(windows)]
    #[test]
    fn the_listed_dirs_split_on_a_colon_on_windows() {
        let listed =
            |list: &'static str| move |name: &str| (name == "TERMINFO_DIRS").then(|| list.into());
        let dirs = |list| SearchPath::from_env(listed(list)).dirs;
        assert_eq!(dirs(r"\a:\b"), [r"\a", r"\b"].map(PathBuf::from));
        assert_eq!(dirs(r"C:\a;D:\b"), ["C", r"\a;D", r"\b"].map(PathBuf::from));
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_where_the_entry_would_be_is_refused_without_a_read() {
        let root = view_test_support::ScratchDir::new("fkeys-fifo").unwrap();
        std::fs::create_dir_all(root.join("r")).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(root.join("r").join("rv-fifo"))
            .status()
            .unwrap();
        assert!(made.success());
        let path = SearchPath::dirs(vec![root.to_path_buf(), fixtures()]);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(database_strings("rv-fifo", &path).is_none()));
        assert_eq!(
            rx.recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(10)
            )),
            Ok(true)
        );
    }

    #[test]
    fn an_editor_view_cannot_read_searches_the_release_builds_list() {
        assert_eq!(
            engine_dirs(Path::new("/nonexistent/view-engine/nvim")),
            OsString::from(RELEASE_DIRS)
        );
        let expected = if cfg!(windows) {
            ""
        } else if cfg!(target_vendor = "apple") {
            "/etc/terminfo:/lib/terminfo:/usr/share/terminfo:/usr/lib/terminfo:\
             /usr/local/share/terminfo:/usr/local/lib/terminfo"
        } else {
            "/etc/terminfo:/lib/terminfo:/usr/share/terminfo"
        };
        assert_eq!(RELEASE_DIRS, expected);
    }

    /// The names a key sequence reaches nvim under, decoded the way view's
    /// reader decodes it, in the one spelling nvim reads each key as.
    fn names(run: &[u8], keys: &FunctionKeys) -> Vec<String> {
        crate::keys::decode_residue_forced_under(run, &[], keys)
            .into_iter()
            .filter_map(|msg| match msg {
                view_core::msg::Msg::Key(key) => Some(key.notation),
                _ => None,
            })
            .flat_map(|notation| view_core::native::keys::canonical_keys(&notation))
            .collect()
    }

    #[cfg(unix)]
    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }

    /// The cells where view types its own keys in place of nvim's name:
    /// the row, nvim's name and view's keys. nvim reads a bare `CSI R` as
    /// F3, which is also the cursor-position report view never types, and
    /// its built-in Suspend string is the two characters `^Z`, which view
    /// types as the characters they are.
    #[cfg(unix)]
    const VIEW_OWN: [(&str, &str, &str); 4] = [
        ("1b5b52", "<F3>", "<none>"),
        ("1b1b5b52", "<M-F3>", "<none>"),
        ("5e5a", "<C-Z>", "^ Z"),
        ("1b5e5a", "<C-Z>", "<M-^> Z"),
    ];

    /// `names.tsv` holds nvim 0.12.4's own names (`keytrans(getcharstr())`
    /// under a pty) for every key string the entries and nvim's built-in
    /// entries name, the CSI and SS3 finals, and each again behind an `ESC`,
    /// on the terminal types of `tests/fixtures/terminfo` and on families
    /// the database lacks (`-viewnodb`), at the stty erase character the
    /// column names. A blank cell is the row's baseline. nvim's Windows
    /// build reads these entries in text mode, which ends most of them at
    /// a `0x1a`, so the table holds on unix.
    #[cfg(unix)]
    #[test]
    fn every_key_reaches_nvim_under_the_name_nvim_gives_it() {
        let table = std::fs::read_to_string(fixtures().join("names.tsv")).unwrap();
        let mut rows = table.lines();
        let header: Vec<&str> = rows.next().unwrap().split('\t').skip(2).collect();
        let tables: Vec<FunctionKeys> = header
            .iter()
            .map(|case| {
                let (term, erase) = case.split_once('|').unwrap();
                let erase = u8::from_str_radix(erase, 16).ok();
                FunctionKeys::for_term_with_erase(
                    Some(term),
                    &SearchPath::dirs(vec![fixtures()]),
                    erase,
                )
            })
            .collect();
        let mut cells = 0;
        let mut own = 0;
        let mut wrong = Vec::new();
        for row in rows {
            let fields: Vec<&str> = row.split('\t').collect();
            let run = hex(fields[0]);
            for (column, keys) in tables.iter().enumerate() {
                let cell = fields.get(column + 2).copied().unwrap_or("");
                let mut named = if cell.is_empty() { fields[1] } else { cell };
                if let Some((_, _, view)) = VIEW_OWN
                    .iter()
                    .find(|(seq, nvim, _)| *seq == fields[0] && *nvim == named)
                {
                    named = view;
                    own += 1;
                }
                let expected = match named {
                    "<none>" => String::new(),
                    named => named.to_string(),
                };
                let expected: Vec<String> = expected
                    .split(' ')
                    .flat_map(view_core::native::keys::canonical_keys)
                    .collect();
                cells += 1;
                let got = names(&run, keys);
                if got != expected {
                    wrong.push(format!(
                        "{} {}: {got:?} != {expected:?}",
                        header[column], fields[0]
                    ));
                }
            }
        }
        assert!(
            wrong.is_empty(),
            "{} of {cells}:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
        assert_eq!(cells, (table.lines().count() - 1) * tables.len());
        assert!(cells > 28_000, "{cells}");
        assert_eq!(own, 64);
    }

    /// An entry `tic` would write: the names `rv`, `bools` booleans, the
    /// key strings of nvim's built-in xterm entry with `strings` laid over
    /// them, and, when `len` is given, an extended section holding one
    /// filler string sized so the whole entry is `len` bytes.
    fn compiled(
        strings: &[(usize, Option<&[u8]>)],
        wide: bool,
        bools: u16,
        len: Option<usize>,
    ) -> Vec<u8> {
        let mut values = builtin_strings(Some("xterm"));
        for &(index, value) in strings {
            values[index] = value.map(<[u8]>::to_vec);
        }
        let mut offsets = Vec::new();
        let mut table = Vec::new();
        for value in &values {
            match value {
                Some(value) => {
                    offsets.push(i16::try_from(table.len()).unwrap());
                    table.extend_from_slice(value);
                    table.push(0);
                }
                None => offsets.push(-1),
            }
        }
        let names = b"rv\0";
        let mut entry = Vec::new();
        let magic = if wide { MAGIC_32 } else { MAGIC_16 };
        let count = |len: usize| u16::try_from(len).unwrap();
        for word in [magic, 3, bools, 1, count(values.len()), count(table.len())] {
            entry.extend_from_slice(&word.to_le_bytes());
        }
        entry.extend_from_slice(names);
        entry.extend(std::iter::repeat_n(1, usize::from(bools)));
        entry.resize(entry.len() + entry.len() % 2, 0);
        entry.extend(std::iter::repeat_n(0xff, if wide { 4 } else { 2 }));
        offsets
            .iter()
            .for_each(|offset| entry.extend_from_slice(&offset.to_le_bytes()));
        entry.extend_from_slice(&table);
        if let Some(len) = len {
            entry.resize(entry.len() + entry.len() % 2, 0);
            let filler = len - entry.len() - EXT_HEADER_LEN - 4 - 4;
            for word in [0, 0, 1, 2, count(filler + 4), 0, 0] {
                entry.extend_from_slice(&word.to_le_bytes());
            }
            entry.extend(std::iter::repeat_n(b'a', filler));
            entry.extend_from_slice(b"\0XX\0");
        }
        entry
    }

    /// The thirteen runs the crafted entries are told apart by.
    const RUNS: [&[u8]; 13] = [
        b"\x1b[99;2~",
        b"\x1b[95;2~",
        b"\x1b[1;2P",
        b"\x1b[A",
        b"\x1bx",
        b"\x1bOQ",
        b"\x1b[97~",
        b"\x1b[96~",
        b"\x1b[98;2~",
        b"\x1bOR",
        b"\x1b[1;3B",
        b"\x1b[1;2R",
        b"\x1b[15~",
    ];

    /// nvim 0.12.4's names for [`RUNS`] under each kind of entry.
    const REFUSED: [&str; 13] = [
        "", "", "<S-F1>", "<Up>", "<M-x>", "<F2>", "", "", "", "<F3>", "<M-Down>", "<S-F3>", "<F5>",
    ];
    const NOVEL: [&str; 13] = [
        "<F13>", "", "<S-F1>", "<Up>", "<M-x>", "<F2>", "", "", "", "<F3>", "<M-Down>", "<F15>",
        "<F5>",
    ];
    const XTERM: [&str; 13] = [
        "", "", "<F13>", "<Up>", "<M-x>", "<F2>", "", "", "", "<F3>", "<M-Down>", "<F15>", "<F5>",
    ];
    const TINY: [&str; 13] = [
        "", "", "<S-F1>", "<Up>", "<M-x>", "<F2>", "<F1>", "<F2>", "", "<F3>", "<M-Down>",
        "<S-F3>", "<F5>",
    ];
    const ALT: [&str; 13] = [
        "", "<F13>", "<S-F1>", "<Up>", "<M-x>", "<F2>", "", "", "", "<F3>", "<M-Down>", "<F15>",
        "<F5>",
    ];

    /// Entries of every kind unibilium refuses, the sizes either side of
    /// its 4096-byte limit, both number widths, both alignments of the
    /// numbers, cancelled and replaced keys, and the search order across
    /// `$TERMINFO`, `~/.terminfo` and `$TERMINFO_DIRS`, each naming
    /// [`RUNS`] as nvim 0.12.4 names them with the same entries in its
    /// search path.
    #[test]
    fn a_compiled_entry_is_read_exactly_where_nvim_reads_it() {
        // a `TERMINFO_DIRS` entry carries no drive on Windows (see
        // `listed`), so the entries sit on the drive of the current folder;
        // the checkout's drive is the current one under cargo
        let parent = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
        std::fs::create_dir_all(&parent).unwrap();
        let root = view_test_support::ScratchDir::new_in(&parent, "fkeys-crafted").unwrap();
        let at = |dir: &str| root.join(dir);
        // unibilium splits the list on `:` on Windows as well, where an
        // entry written without its drive names a folder on the current one
        let listed = |dir: &str| {
            let path = at(dir);
            let mut parts = path.components().peekable();
            if let Some(std::path::Component::Prefix(_)) = parts.peek() {
                parts.next();
            }
            parts.collect::<PathBuf>()
        };
        let put = |dir: &str, term: &str, entry: &[u8]| {
            let sub = if dir.ends_with("72") { "" } else { &term[..1] };
            let path = at(dir).join(sub);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join(term), entry).unwrap();
        };
        let kf = key_index;
        let with = |strings: &[(usize, Option<&[u8]>)], len| compiled(strings, true, 0, Some(len));
        let thirteen = |run: &'static [u8]| [(kf(13), Some(run))];
        let novel = with(&thirteen(b"\x1b[99;2~"), 4066);
        let alt = with(&thirteen(b"\x1b[95;2~"), 4060);
        let word = |mut entry: Vec<u8>, at: usize, word: i16| {
            entry[at..at + 2].copy_from_slice(&word.to_le_bytes());
            entry
        };
        let offsets_at = HEADER_LEN + 4 + 4;
        let table_len = usize::from(u16::from_le_bytes([novel[10], novel[11]]));
        let table_end = offsets_at + (key_index(LAST_KEY) + 1) * 2 + table_len;
        let mut nonul = novel.clone();
        nonul[table_end - 1] = b'x';
        let tiny = |bools| {
            let mut strings: Vec<(usize, Option<&[u8]>)> = (0..=key_index(LAST_KEY))
                .map(|index| (index, None))
                .collect();
            strings[kf(1)].1 = Some(b"\x1b[97~");
            strings[kf(2)].1 = Some(b"\x1b[96~");
            compiled(&strings, false, bools, None)
        };
        let xterm_rv = [
            (kf(13), Some(&b"\x1b[99;2~"[..])),
            (kf(14), None),
            (kf(2), Some(&b"\x1b[A"[..])),
        ];
        let arrow = [(kf(2), Some(&b"\x1b[A"[..])), (kf(5), Some(&b"\x1bx"[..]))];
        let gap = [(kf(4), None), (kf(5), Some(&b"\x1b[1;2P"[..]))];
        let wide = [
            (kf(13), Some(&b"\x1b[99;2~"[..])),
            (kf(14), Some(&b"\x1b[98;2~"[..])),
        ];
        let xterm_entry = std::fs::read(fixtures().join("x/xterm-256color")).unwrap();
        // kf14's last byte and NUL become a CR LF, so a text-mode read
        // moves kf15's string one byte on
        let table_at = table_end - table_len;
        let kf15_at = table_at
            + usize::from(u16::from_le_bytes([
                novel[offsets_at + kf(15) * 2],
                novel[offsets_at + kf(15) * 2 + 1],
            ]));
        let mut crlf = novel.clone();
        crlf[kf15_at - 2..kf15_at].copy_from_slice(b"\r\n");
        let mut cr = novel.clone();
        cr[table_end - 40] = b'\r';
        // the C runtime's text mode, which nvim's Windows build reads an
        // entry in, stops at the `0x1a` and drops the CR of a CR LF
        let unix_or_windows = |unix: [&'static str; 13], windows: [&'static str; 13]| {
            if cfg!(windows) {
                windows
            } else {
                unix
            }
        };
        // kf13 is the table's last string, and the byte after it stands
        // where its NUL was
        let last = {
            let mut strings: Vec<(usize, Option<&[u8]>)> = (kf(13) + 1
                ..builtin_strings(Some("xterm")).len())
                .map(|index| (index, None))
                .collect();
            strings.push((kf(13), Some(b"\x1b[99;2~")));
            let mut entry = compiled(&strings, true, 0, None);
            if let Some(nul) = entry.last_mut() {
                *nul = b'Q';
            }
            entry
        };
        let bad: [(&str, Vec<u8>, [&str; 13]); 38] = [
            ("rv-real", xterm_entry, unix_or_windows(XTERM, REFUSED)),
            (
                "rv-last",
                last,
                [
                    "<F13>", "", "<S-F1>", "<Up>", "<M-x>", "<F2>", "", "", "", "<F3>", "<M-Down>",
                    "<S-F3>", "<F5>",
                ],
            ),
            (
                "rv-crlf",
                crlf,
                unix_or_windows(NOVEL, {
                    let mut names = NOVEL;
                    names[11] = "<S-F3>";
                    names
                }),
            ),
            ("rv-cr", cr, NOVEL),
            ("rv-novel", novel.clone(), NOVEL),
            (
                "rv-novel-l",
                compiled(&thirteen(b"\x1b[99;2~"), false, 0, Some(4044)),
                unix_or_windows(NOVEL, REFUSED),
            ),
            (
                "rv-arrow",
                with(&arrow, 4092),
                unix_or_windows(
                    [
                        "", "", "<F13>", "<F2>", "<F5>", "<F2>", "", "", "", "<F3>", "<M-Down>",
                        "<F15>", "<F5>",
                    ],
                    REFUSED,
                ),
            ),
            ("rv-gap", with(&gap, 4062), REFUSED),
            ("rv-wide", with(&wide, 4090), {
                let mut names = NOVEL;
                names[8] = "<F14>";
                unix_or_windows(names, REFUSED)
            }),
            ("rv-o", tiny(0), unix_or_windows(TINY, REFUSED)),
            ("rv-ooo", tiny(1), unix_or_windows(TINY, REFUSED)),
            ("rv-big", with(&thirteen(b"\x1b[99;2~"), 7082), REFUSED),
            ("rv-alt", alt.clone(), ALT),
            ("rv-t0", Vec::new(), REFUSED),
            ("rv-t11", novel[..11].to_vec(), REFUSED),
            ("rv-t12", novel[..12].to_vec(), REFUSED),
            ("rv-t1000", novel[..1000].to_vec(), REFUSED),
            ("rv-t-1", novel[..novel.len() - 1].to_vec(), REFUSED),
            ("rv-magic", word(novel.clone(), 0, 0), REFUSED),
            ("rv-negcount", word(novel.clone(), 2, -1), REFUSED),
            ("rv-hugetable", word(novel.clone(), 10, i16::MAX), REFUSED),
            ("rv-oddcount", word(novel.clone(), 8, 30_000), REFUSED),
            (
                "rv-badoff",
                word(novel.clone(), offsets_at + kf(1) * 2, 32_000),
                REFUSED,
            ),
            ("rv-nonul", nonul, NOVEL),
            (
                "rv-offk13",
                word(novel.clone(), offsets_at + kf(13) * 2, 32_000),
                REFUSED,
            ),
            (
                "rv-negoff",
                word(novel.clone(), offsets_at + kf(13) * 2, -2),
                REFUSED,
            ),
            ("rv-sz39", with(&thirteen(b"\x1b[99;2~"), 4095), NOVEL),
            ("rv-sz40", with(&thirteen(b"\x1b[99;2~"), 4096), NOVEL),
            ("rv-sz41", with(&thirteen(b"\x1b[99;2~"), 4097), REFUSED),
            ("rv-sz42", with(&thirteen(b"\x1b[99;2~"), 4098), REFUSED),
            ("rv-sz43", with(&thirteen(b"\x1b[99;2~"), 4099), REFUSED),
            ("rv-sz44", with(&thirteen(b"\x1b[99;2~"), 4100), REFUSED),
            ("xterm-rv", with(&xterm_rv, 4118), XTERM),
            (
                "xterm-rs",
                with(&xterm_rv, 4042),
                unix_or_windows(
                    [
                        "<F13>", "", "<S-F1>", "<F2>", "<M-x>", "<F2>", "", "", "", "<F3>",
                        "<M-Down>", "<S-F3>", "<F5>",
                    ],
                    XTERM,
                ),
            ),
            ("mintty-direct", with(&[], 4114), REFUSED),
            ("xterm-direct256", with(&[], 4161), XTERM),
            ("xterm-16color", with(&[], 4220), XTERM),
            ("mintty", with(&[], 4088), XTERM),
        ];
        for (term, entry, _) in &bad {
            put("bad", term, entry);
        }
        put("fall/A", "rv-fall", &novel[..100]);
        put("fall/B", "rv-fall", &novel);
        put("hex/72", "rv-hex", &novel);
        put("lh/72", "rv-lh", &alt);
        put("lh", "rv-lh", &novel);
        put("ordT", "rv-ord", &alt);
        put("ordH/.terminfo", "rv-ord", &novel);
        put("ordD2", "rv-ord", &novel);
        put("cwd", "rv-cwd", &novel);
        put("hs/.terminfo", "rv-hstop", &novel[..100]);
        put("hsD", "rv-hstop", &novel);
        put("lsA", "rv-lstop", &novel[..100]);
        put("lsB", "rv-lstop", &novel);
        put("lnh", "rv-lnohex", &novel[..100]);
        put("lnh/72", "rv-lnohex", &novel);
        put("dirB", "rv-isdir", &novel);
        std::fs::create_dir_all(at("dirA/r/rv-isdir")).unwrap();
        for dir in ["ordD1", "home"] {
            std::fs::create_dir_all(at(dir)).unwrap();
        }
        let os = |dir: &str| Some(at(dir).into_os_string());
        let list = |dirs: &str| {
            let dirs: Vec<String> = dirs
                .split(':')
                .map(|dir| match dir {
                    "" => String::new(),
                    dir => listed(dir).to_string_lossy().into_owned(),
                })
                .collect();
            Some(std::ffi::OsString::from(dirs.join(":")))
        };
        type Case<'a> = (&'a str, [Option<std::ffi::OsString>; 3], [&'a str; 13]);
        let mut cases: Vec<Case> = bad
            .iter()
            .map(|(term, _, names)| (*term, [os("bad"), None, None], *names))
            .collect();
        cases.extend([
            (
                "rv-novel/../rv-novel",
                [os("bad/r/.."), None, None],
                REFUSED,
            ),
            (".rv", [os("bad"), None, None], REFUSED),
            ("rv-novel", [os("nowhere"), None, None], REFUSED),
            ("rv-fall", [os("fall/A"), None, list("fall/B")], NOVEL),
            ("rv-hex", [os("hex"), None, None], NOVEL),
            ("rv-lh", [os("lh"), None, None], NOVEL),
            ("rv-ord", [os("ordT"), os("ordH"), list("ordD1:ordD2")], ALT),
            ("rv-ord", [None, os("ordH"), list("ordD1:ordD2")], NOVEL),
            ("rv-ord", [None, None, list("ordD1::ordD2")], NOVEL),
            ("rv-cwd", [Some("".into()), None, None], REFUSED),
            ("rv-cwd", [None, None, Some("".into())], REFUSED),
            ("xterm-rv", [None, None, None], XTERM),
            ("rv-hstop", [None, os("hs"), list("hsD")], REFUSED),
            ("rv-lstop", [None, None, list("lsA:lsB")], REFUSED),
            ("rv-lnohex", [os("lnh"), None, None], REFUSED),
            // Windows refuses to open a directory as a file, which the
            // search passes over as it does a file it may not read
            (
                "rv-isdir",
                [None, None, list("dirA:dirB")],
                if cfg!(windows) { NOVEL } else { REFUSED },
            ),
        ]);
        let keep = std::env::var_os("VIEW_FKEYS_CRAFTED");
        if let Some(keep) = &keep {
            copy_tree(&root, Path::new(keep));
        }
        let mut wrong = Vec::new();
        for (term, [terminfo, home, terminfo_dirs], expected) in &cases {
            let home = home.clone().or_else(|| os("home"));
            let env = |name: &str| match name {
                "TERMINFO" => terminfo.clone(),
                "HOME" => home.clone(),
                "TERMINFO_DIRS" => terminfo_dirs.clone(),
                _ => None,
            };
            if keep.is_some() {
                let show = |value: &Option<std::ffi::OsString>| {
                    value
                        .as_ref()
                        .map_or("-".into(), |value| value.to_string_lossy().into_owned())
                };
                println!(
                    "CASE\t{term}\t{}\t{}\t{}\t{}",
                    show(terminfo),
                    show(&home),
                    show(terminfo_dirs),
                    expected.join("\t")
                );
            }
            let keys = FunctionKeys::for_term(Some(term), &SearchPath::from_env(env));
            for (run, expected) in RUNS.iter().zip(expected) {
                let got = names(run, &keys);
                if got != view_core::native::keys::canonical_keys(expected) {
                    wrong.push(format!(
                        "{term} {terminfo:?} {terminfo_dirs:?}: {run:?} {got:?} != {expected:?}"
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        assert_eq!(cases.len() * RUNS.len(), 702);
    }

    fn copy_tree(from: &Path, to: &Path) {
        for entry in std::fs::read_dir(from).unwrap().flatten() {
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                std::fs::create_dir_all(&target).unwrap();
                copy_tree(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    /// Every entry the host's database holds parses unless unibilium
    /// would refuse it for its size. A host with no database has nothing to
    /// read, and the crafted entries above hold the rules.
    #[test]
    fn every_entry_the_host_holds_parses_within_the_limit() {
        let mut read = 0;
        for dir in SearchPath::from_env(|_| None).dirs {
            for sub in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                for entry in std::fs::read_dir(sub.path())
                    .into_iter()
                    .flatten()
                    .flatten()
                {
                    let Ok(bytes) = std::fs::read(entry.path()) else {
                        continue;
                    };
                    read += 1;
                    assert_eq!(
                        parse(&bytes[..bytes.len().min(MAX_ENTRY)]).is_some(),
                        bytes.len() <= MAX_ENTRY,
                        "{}",
                        entry.path().display()
                    );
                }
            }
        }
        eprintln!("{read} entries read");
    }
}
