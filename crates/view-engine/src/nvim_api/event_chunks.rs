//! Which Lua chunks run on an event, and how they read a buffer's options.
//!
//! `vim.bo[buf]`, `nvim_buf_call` and `nvim_get_option_value` with
//! `buf =` make nvim allocate its autocommand window for a buffer no window
//! of the current tab page shows, and that window takes a window handle.
//! A chunk that runs on an event spends it at a moment set by when the
//! event fired, so the next window a person opens gets a different handle.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Every chunk that registers an autocommand, a timer or a scheduled
/// callback, or that view sends on an event, with the spellings
/// [`WINDOWED_READS`] it is allowed and the grounds for them.
const EVENT_DRIVEN: &[(&str, &[&str], &str)] = &[
    (
        "AI_FS_WRITE_CHUNK",
        &["vim.bo[", "nvim_buf_call"],
        "runs when an agent writes a file, and the write runs in \
         the buffer",
    ),
    ("CHANNEL_LEAVE_CHUNK", &[], ""),
    (
        "CHECKTIME_CHUNK",
        &["nvim_buf_call"],
        "the forced reload follows the person's answer to the \
         conflict prompt and runs `:edit!` in the buffer",
    ),
    ("FAR_CREATE_CHUNK", &[], ""),
    ("FAR_DELETE_CHUNK", &[], ""),
    ("FAR_GIT_CHUNK", &[], ""),
    ("FAR_GREP_CHUNK", &[], ""),
    ("FAR_PREVIEW_CHUNK", &[], ""),
    ("FAR_TREE_CHUNK", &[], ""),
    (
        "FIT_CHUNK",
        &["vim.bo["],
        "reads the buffer of the current window",
    ),
    ("HOLD_NOTIFY_CHUNK", &[], ""),
    ("HOLD_OPTION_CHUNK", &[], ""),
    ("HOLD_WINDOW_OPTION_CHUNK", &[], ""),
    (
        "LOAD_HIDDEN_CHUNK",
        &["vim.bo["],
        "runs when a review asks for the file an agent proposed a \
         change to, and its autocommand reads no option",
    ),
    ("NOTIFY_SINK_CHUNK", &[], ""),
    (
        "OPEN_HANDOFF_CHUNK",
        &["nvim_buf_call"],
        "runs the read of the file nvim is loading inside that \
         file's buffer, which the read needs",
    ),
    (
        "OPEN_NATIVE_WINDOW_CHUNK",
        &["vim.bo["],
        "sets the options of the scratch buffer it makes for a \
         surface view opens",
    ),
    ("ORPHAN_FUSE_CHUNK", &[], ""),
    (
        "PRESERVE_CHANGED_CHUNK",
        &["nvim_buf_call"],
        "`:preserve` writes the current buffer's swap alone, and the \
         engine is stopped right after it",
    ),
    ("REATTACH_CHUNK", &[], ""),
    ("REGISTER_BRIDGE_CHUNK", &[], ""),
    ("REGISTER_BUFFERS_CHUNK", &[], ""),
    ("REGISTER_COMMAND_CHUNK", &[], ""),
    ("REGISTER_MAPPINGS_CHUNK", &[], ""),
    ("REGISTER_WINDOW_STATUS_CHUNK", &[], ""),
    ("REPLAY_FLUSH_CHUNK", &[], ""),
    (
        "REVIEW_SHOW_CHUNK",
        &["nvim_buf_call"],
        "`hand_back` maps the person's own keys back with `mapset`, \
         which writes to the current buffer alone",
    ),
    ("SESSION_INFO_LUA", &[], ""),
    ("SWAP_COPIES_CHUNK", &[], ""),
    ("SWAP_RECOVERY_CHUNK", &[], ""),
    (
        "ZOOM_WINDOW_CHUNK",
        &["vim.bo["],
        "runs on a zoom key and reads the buffer of a window on the \
         current tab page",
    ),
];

/// The calls that put a chunk on an event.
const TRIGGERS: &[&str] = &[
    "nvim_create_autocmd",
    "vim.schedule",
    "defer_fn",
    "new_timer",
];

/// The spellings that allocate the autocommand window for a buffer no
/// window of the current tab page shows. `vim.fn.getbufvar` allocates none.
const WINDOWED_READS: &[&str] = &["vim.bo[", "nvim_buf_call", "nvim_get_option_value("];

/// Every source under `src/`, with any `mod tests` block cut off.
fn sources() -> Vec<(PathBuf, String)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .expect("the source directory must be readable")
            .map(|entry| entry.expect("a directory entry").path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let text = std::fs::read_to_string(&path).expect("a source must be readable");
                let text = match text.find("\n#[cfg(test)]\nmod tests") {
                    Some(at) => text[..at].to_owned(),
                    None => text,
                };
                out.push((path, text));
            }
        }
    }
    let mut out = Vec::new();
    walk(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut out);
    assert!(!out.is_empty(), "no source was walked");
    out
}

/// Every `macro_rules!` body under `src/`, by name.
fn macros(sources: &[(PathBuf, String)]) -> HashMap<String, String> {
    let mut found = HashMap::new();
    for (_, text) in sources {
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            let Some(rest) = line.trim_start().strip_prefix("macro_rules! ") else {
                continue;
            };
            let name = rest.trim_end_matches(['{', ' ']).to_owned();
            let body: Vec<&str> = lines.by_ref().take_while(|line| *line != "}").collect();
            found.insert(name, body.join("\n"));
        }
    }
    found
}

/// `text` with every `name!()` a [`macros`] body names written out.
fn expand(text: &str, macros: &HashMap<String, String>, depth: u8) -> String {
    if depth == 0 {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("!()") {
        let head = &rest[..at];
        let start = head
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .map_or(0, |i| i + 1);
        out.push_str(&head[..start]);
        match macros.get(&head[start..]) {
            Some(body) => out.push_str(&expand(body, macros, depth - 1)),
            None => out.push_str(&rest[start..at + 3]),
        }
        rest = &rest[at + 3..];
    }
    out.push_str(rest);
    out
}

/// Every `&str` constant named `..._CHUNK` or `..._LUA` under `src/`,
/// as its name, its file and its declaration with macros written out.
fn chunks() -> Vec<(String, PathBuf, String)> {
    let sources = sources();
    let macros = macros(&sources);
    let mut found = Vec::new();
    for (path, text) in &sources {
        let lines: Vec<&str> = text.lines().collect();
        let mut at = 0;
        while at < lines.len() {
            let Some(name) = declared_chunk(lines[at]) else {
                at += 1;
                continue;
            };
            let mut end = at;
            while !closes(lines[end], end == at) {
                end += 1;
            }
            let body = expand(&lines[at..=end].join("\n"), &macros, 8);
            found.push((name.to_owned(), path.clone(), body));
            at = end + 1;
        }
    }
    found
}

/// The name a chunk declaration on `line` declares.
fn declared_chunk(line: &str) -> Option<&str> {
    let (_, rest) = line.split_once("const ")?;
    let (name, ty) = rest.split_once(':')?;
    let chunk = name.ends_with("_CHUNK") || name.ends_with("_LUA");
    let named = name
        .chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    (chunk && named && ty.trim_start().starts_with("&str")).then_some(name)
}

/// Whether `line` ends the declaration: its own line ending the statement,
/// a `concat!` closing, or a string literal closing.
fn closes(line: &str, first: bool) -> bool {
    let line = line.trim_end();
    (first && line.ends_with(';'))
        || (!first
            && (line.trim_start() == ");"
                || (line.ends_with("\";") && !line.ends_with("\\\";"))
                || line.ends_with("\"#;")))
}

/// Whether `body` spells `read`, counting `nvim_get_option_value(` only
/// where its arguments name a buffer.
fn spells(body: &str, read: &str) -> bool {
    if read != "nvim_get_option_value(" {
        return body.contains(read);
    }
    body.match_indices(read).any(|(at, _)| {
        let args = &body[at + read.len()..];
        args.split(')')
            .next()
            .is_some_and(|args| args.contains("buf ="))
    })
}

/// A chunk that puts itself on an event joins the table, so the read rule
/// below reaches it; a row naming no chunk is a row for a chunk renamed or
/// gone.
#[test]
fn every_chunk_that_runs_on_an_event_is_in_the_table() {
    let chunks = chunks();
    let listed: Vec<&str> = EVENT_DRIVEN.iter().map(|(name, _, _)| *name).collect();
    let missing: Vec<String> = chunks
        .iter()
        .filter(|(name, _, body)| {
            TRIGGERS.iter().any(|t| body.contains(t)) && !listed.contains(&name.as_str())
        })
        .map(|(name, path, _)| format!("{name} ({})", path.display()))
        .collect();
    assert!(
        missing.is_empty(),
        "these chunks register an autocommand, a timer or a scheduled \
         callback and are missing from EVENT_DRIVEN: {missing:?}"
    );
    for name in listed {
        assert!(
            chunks.iter().any(|(found, _, _)| found == name),
            "EVENT_DRIVEN names {name}, which no source under src/ declares"
        );
    }
}

/// An event-driven chunk reads a buffer's options through `getbufvar`,
/// unless its row states the grounds for a spelling, and a row's grounds
/// name only spellings its chunk still holds.
#[test]
fn an_event_driven_chunk_reads_buffer_options_without_a_window() {
    let chunks = chunks();
    for (name, allowed, grounds) in EVENT_DRIVEN {
        let found = chunks.iter().find(|(found, _, _)| found == name);
        assert!(found.is_some(), "{name} is declared nowhere under src/");
        let Some((_, path, body)) = found else {
            continue;
        };
        assert_eq!(
            allowed.is_empty(),
            grounds.is_empty(),
            "{name}: an allowed spelling carries grounds, and grounds \
             allow a spelling"
        );
        for read in WINDOWED_READS {
            let spelled = spells(body, read);
            let excused = allowed.contains(read);
            assert!(
                !spelled || excused,
                "{name} ({}) spells `{read}`, which spends a window handle \
                 at the moment its event fires; read the option with \
                 `vim.fn.getbufvar`, or state the grounds in EVENT_DRIVEN",
                path.display()
            );
            assert!(
                spelled || !excused,
                "{name}: EVENT_DRIVEN allows `{read}`, which the chunk no \
                 longer spells"
            );
        }
    }
}
