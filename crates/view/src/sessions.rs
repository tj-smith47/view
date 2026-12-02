//! Detachable sessions: where a session's server is placed before the spawn,
//! the running session a launch attaches to, the flags that list and stop
//! sessions, and what view owes the shell and the session directory when it
//! leaves.

use anyhow::Result;
use view_core::model::Model;
use view_core::msg::EngineLeave;
use view_engine::process::EngineConfig;

/// The refusal a detachable session meets where view cannot run one.
const WINDOWS_REFUSAL: &str = "Detachable sessions arrive with Windows support.";

/// view's flags for detachable sessions.
#[derive(clap::Args, Default)]
pub(crate) struct SessionArgs {
    /// Runs the editor as a session that keeps running when view detaches
    /// from it or loses its terminal, named after the working directory.
    #[arg(long)]
    pub(crate) detachable: bool,
    /// Runs the editor as the detachable session `NAME`.
    #[arg(long, value_name = "NAME")]
    pub(crate) session: Option<String>,
    /// Attaches to a running session: the only one when `TARGET` is left
    /// out, the session named `TARGET`, or the editor listening on the
    /// socket `TARGET` when it holds a `/`.
    #[arg(
        long,
        value_name = "TARGET",
        num_args = 0..=1,
        conflicts_with_all = ["detachable", "session", "list", "kill"]
    )]
    pub(crate) connect: Option<Option<String>>,
    /// Lists the sessions running on this host, and exits.
    #[arg(long, value_name = "HOST", num_args = 0..=1, conflicts_with_all = ["kill", "detachable", "session"])]
    list: Option<Option<String>>,
    /// Stops the session `NAME`, and exits. Refused while it holds unsaved
    /// changes.
    #[arg(long, value_name = "NAME", conflicts_with_all = ["detachable", "session"])]
    kill: Option<String>,
    /// With `--kill`: discards unsaved changes, and kills a server that does
    /// not answer.
    #[arg(long, requires = "kill")]
    force: bool,
}

impl SessionArgs {
    /// Hands a word starting with `-` that clap took as the value of
    /// `--connect` or `--list` back to the front of `editor_args`, and
    /// leaves that flag with no value.
    pub(crate) fn return_dashed_values(&mut self, editor_args: &mut Vec<std::ffi::OsString>) {
        for slot in [&mut self.connect, &mut self.list].into_iter().flatten() {
            if let Some(word) = slot.take_if(|word| word.starts_with('-')) {
                editor_args.insert(0, word.into());
            }
        }
    }

    /// Whether these flags reach a session: start one, attach to one, list
    /// them or stop one.
    pub(crate) fn reach_sessions(&self) -> bool {
        self.detachable() || self.connect.is_some() || self.list.is_some() || self.kill.is_some()
    }

    /// Whether these flags ask for a detachable session.
    pub(crate) fn detachable(&self) -> bool {
        self.detachable || self.session.is_some()
    }
}

/// Runs `--list` or `--kill`, ahead of any engine and of the terminal, and
/// returns the exit code. `None` when neither was given. On unix the
/// outcome is printed here: the listing to stdout, a refusal to stderr.
///
/// # Errors
///
/// On Windows, which runs no detachable session.
pub(crate) fn run_command(args: &SessionArgs) -> Result<Option<i32>> {
    if args.list.is_none() && args.kill.is_none() {
        return Ok(None);
    }
    refusal(cfg!(windows), args.reach_sessions())?;
    #[cfg(unix)]
    {
        let outcome = match (&args.list, &args.kill) {
            (Some(host), _) => list_command(host.as_deref()),
            (None, Some(name)) => kill_command(name, args.force),
            (None, None) => Ok(String::new()),
        };
        Ok(Some(match outcome {
            Ok(out) => {
                print!("{out}");
                0
            }
            Err(why) => {
                eprintln!("view: {why}");
                1
            }
        }))
    }
    #[cfg(not(unix))]
    Ok(Some(1))
}

/// What `--list` prints: a row per session, nothing when none runs.
#[cfg(unix)]
fn list_command(host: Option<&str>) -> Result<String, String> {
    if host.is_some() {
        return Err(REMOTE_REFUSAL.to_owned());
    }
    Ok(aligned(&rows(&running()?)))
}

/// Stops the session `name`, printing nothing when it stops.
#[cfg(unix)]
fn kill_command(name: &str, force: bool) -> Result<String, String> {
    use view_engine::sessions::StopError;
    let slot = view_engine::sessions::find(name).map_err(|err| err.to_string())?;
    match slot.stop(force, view_engine::sessions::PROBE_WAIT) {
        Ok(()) => Ok(String::new()),
        Err(StopError::Unsaved(names)) => Err(format!(
            "session '{name}' has unsaved changes: {}. Use --force to discard them.",
            names.join(", ")
        )),
        Err(StopError::NotRunning) => Err(not_running(name)),
        Err(StopError::NotAnswering) if force => Err(format!(
            "session '{name}' does not answer and has no pid file to kill it by."
        )),
        Err(StopError::StillRunning) if !force => Err(format!(
            "session '{name}' is still running. Use --force to kill it."
        )),
        Err(StopError::NotAnswering) => Err(format!(
            "session '{name}' does not answer. Use --force to kill it."
        )),
        Err(err) => Err(format!("session '{name}': {err}")),
    }
}

/// This host's sessions, as `view_engine::sessions::list` finds them.
#[cfg(unix)]
fn running() -> Result<Vec<view_engine::sessions::Listed>, String> {
    view_engine::sessions::list(view_engine::sessions::PROBE_WAIT).map_err(|err| err.to_string())
}

/// The refusal a session on another host meets until view reaches one.
#[cfg(unix)]
const REMOTE_REFUSAL: &str = "sessions on another host are not available yet";

#[cfg(unix)]
fn not_running(name: &str) -> String {
    format!("no session '{name}' is running")
}

/// What `--connect` was given.
#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum Target<'a> {
    /// No value: the only session running.
    Only,
    /// A session of this host, by name.
    Name(&'a str),
    /// The socket of any editor.
    Path(&'a str),
    /// A session on another host.
    Remote {
        /// The host, as ssh resolves it.
        host: &'a str,
        /// The session's name there.
        name: &'a str,
    },
}

/// Reads a `--connect` value: a `/` makes it a path, `HOST:NAME` a session
/// on another host, anything else a name. A `:` that leaves either side
/// empty is refused, since nvim would read the value as a TCP address.
#[cfg(unix)]
fn target(value: Option<&str>) -> Result<Target<'_>, String> {
    let Some(value) = value else {
        return Ok(Target::Only);
    };
    if value.contains('/') {
        return Ok(Target::Path(value));
    }
    match value.split_once(':') {
        None => Ok(Target::Name(value)),
        Some((host, name)) if !host.is_empty() && !name.is_empty() => {
            Ok(Target::Remote { host, name })
        }
        Some(_) => Err(format!(
            "{value:?} is no session: name one, a socket path, or HOST:NAME"
        )),
    }
}

/// The name of the only session among `rows`, each led by its name, else
/// the refusal that lists them or says none runs.
#[cfg(unix)]
fn only(rows: &[Vec<String>]) -> Result<String, String> {
    match rows {
        [] => Err("no sessions are running. Start one with view --detachable.".to_owned()),
        [one] => Ok(one.first().cloned().unwrap_or_default()),
        many => Err(format!(
            "{} sessions are running; name one:\n{}",
            many.len(),
            aligned(many).trim_end_matches('\n')
        )),
    }
}

/// A row of the session table per session `listed` holds, `~` for the home
/// directory.
#[cfg(unix)]
fn rows(listed: &[view_engine::sessions::Listed]) -> Vec<Vec<String>> {
    use view_engine::sessions::Status;
    let home = std::env::home_dir();
    let row = |one: &view_engine::sessions::Listed| match one.status() {
        Status::Answers(info) => answering(
            one.name(),
            info.pid(),
            &tilde(info.cwd(), home.as_deref()),
            info.unsaved().len(),
            info.uis(),
        ),
        Status::Silent { pid } => silent(one.name(), *pid),
    };
    listed.iter().map(row).collect()
}

/// The row of a session whose server answered.
#[cfg(unix)]
fn answering(name: &str, pid: u32, cwd: &str, unsaved: usize, uis: u64) -> Vec<String> {
    vec![
        name.to_owned(),
        format!("pid {pid}"),
        cwd.to_owned(),
        format!("{unsaved} unsaved"),
        match uis {
            0 => "detached".to_owned(),
            n => format!("attached ({n})"),
        },
    ]
}

/// The row of a session whose server gave no answer.
#[cfg(unix)]
fn silent(name: &str, pid: Option<u32>) -> Vec<String> {
    vec![
        name.to_owned(),
        pid.map_or_else(|| "pid ?".to_owned(), |pid| format!("pid {pid}")),
        "not answering".to_owned(),
    ]
}

/// `dir` with the home directory written `~`, whether `dir` names the home
/// as `home` spells it or by the path its symbolic links resolve to.
#[cfg(unix)]
fn tilde(dir: &std::path::Path, home: Option<&std::path::Path>) -> String {
    // an editor reports its directory resolved, and a home can sit behind a
    // link (macOS keeps `/var` and `/tmp` under `/private`)
    let resolved = home.and_then(|home| std::fs::canonicalize(home).ok());
    let rest = home
        .and_then(|home| dir.strip_prefix(home).ok())
        .or_else(|| {
            resolved
                .as_deref()
                .and_then(|home| dir.strip_prefix(home).ok())
        });
    match rest {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => dir.display().to_string(),
    }
}

/// `rows` as lines indented two spaces, each column padded to its widest
/// cell, three spaces between columns apart from two after the pid. A
/// row's last cell is written as it is.
#[cfg(unix)]
fn aligned(rows: &[Vec<String>]) -> String {
    let mut widths = Vec::new();
    for row in rows {
        // a row's last cell is never padded, so a short row's last cell
        // leaves the longer rows' columns as they are
        let padded = row.len().saturating_sub(1);
        for (at, cell) in row.iter().take(padded).enumerate() {
            let width = cell.chars().count();
            match widths.get_mut(at) {
                Some(widest) => *widest = width.max(*widest),
                None => widths.push(width),
            }
        }
    }
    let mut out = String::new();
    for row in rows {
        let mut line = String::from("  ");
        for (at, cell) in row.iter().enumerate() {
            line.push_str(cell);
            if at + 1 < row.len() {
                let pad = widths
                    .get(at)
                    .map_or(0, |widest| widest.saturating_sub(cell.chars().count()));
                let gap = if at == 1 { 2 } else { 3 };
                line.push_str(&" ".repeat(pad + gap));
            }
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// The detachable session this view runs, empty for a default one.
#[derive(Clone, Default)]
pub(crate) struct Session {
    #[cfg(unix)]
    slot: Option<view_engine::sessions::SessionSlot>,
    /// The socket `--connect` named by path, a server this view did not
    /// start.
    #[cfg(unix)]
    socket: Option<String>,
}

impl Session {
    /// Places the session `cfg` spawns: a default session returns `cfg`
    /// unchanged, and a detachable one is allocated under the name `named`,
    /// else the working directory's, and set on `cfg`.
    ///
    /// # Errors
    ///
    /// On Windows when `detachable`, and when the session directory or the
    /// name is refused.
    ///
    /// With `--connect`, the session or the socket it names is attached to
    /// in place of a spawn, and a refusal is printed to stderr and answered
    /// as `Err` carrying the status view exits with.
    pub(crate) fn place(
        cfg: EngineConfig,
        args: &SessionArgs,
        detachable: bool,
    ) -> Result<Result<(EngineConfig, Self), i32>> {
        refusal(cfg!(windows), detachable || args.reach_sessions())?;
        #[cfg(unix)]
        if let Some(value) = &args.connect {
            return Ok(Self::connect(cfg, value.as_deref()).map_err(|why| {
                eprintln!("view: {why}");
                1
            }));
        }
        if !detachable {
            return Ok(Ok((cfg, Self::default())));
        }
        Self::allocate(cfg, args.session.as_deref()).map(Ok)
    }

    /// `cfg` attached to what `value` names. A session by name carries its
    /// slot, so it is marked, finished and respawned as one this view
    /// started; any other socket is attached as a guest.
    #[cfg(unix)]
    fn connect(cfg: EngineConfig, value: Option<&str>) -> Result<(EngineConfig, Self), String> {
        use view_engine::process::{AttachTarget, EngineAddr};
        use view_engine::sessions::{Status, PROBE_WAIT};
        let name = match target(value)? {
            Target::Only => only(&rows(&running()?))?,
            Target::Name(name) => name.to_owned(),
            Target::Path(path) => {
                if view_engine::sessions::probe_at(std::path::Path::new(path), PROBE_WAIT).is_none()
                {
                    return Err(format!("no editor listens on {path}"));
                }
                let target = AttachTarget::new(EngineAddr::Socket(path.into()), true);
                let socket = Some(path.to_owned());
                return Ok((cfg.with_connect(target), Self { slot: None, socket }));
            }
            Target::Remote { .. } => return Err(REMOTE_REFUSAL.to_owned()),
        };
        let slot = view_engine::sessions::find(&name).map_err(|err| err.to_string())?;
        match slot.probe(PROBE_WAIT) {
            None => {
                slot.sweep();
                return Err(not_running(&name));
            }
            Some(Status::Answers(_)) => {}
            Some(Status::Silent { .. }) => return Err(format!("session '{name}' does not answer")),
        }
        let target = AttachTarget::new(EngineAddr::Socket(slot.socket().to_path_buf()), true);
        let slot = Some(slot);
        Ok((cfg.with_connect(target), Self { slot, socket: None }))
    }

    #[cfg(unix)]
    fn allocate(cfg: EngineConfig, named: Option<&str>) -> Result<(EngineConfig, Self)> {
        let cwd = std::env::current_dir().unwrap_or_default();
        let name = session_name(named, &cwd);
        let slot = view_engine::sessions::allocate(&name)?;
        let cfg = cfg.with_session(slot.clone());
        let slot = Some(slot);
        Ok((cfg, Self { slot, socket: None }))
    }

    #[cfg(not(unix))]
    fn allocate(cfg: EngineConfig, _named: Option<&str>) -> Result<(EngineConfig, Self)> {
        Ok((cfg, Self::default()))
    }

    /// `cfg` for a respawn: a dead detachable session starts again under its
    /// own name.
    pub(crate) fn carry(&self, cfg: EngineConfig) -> EngineConfig {
        #[cfg(unix)]
        if let Some(slot) = &self.slot {
            return cfg.with_session(slot.clone());
        }
        cfg
    }

    /// Tells `model`'s supervision which detachable session it runs.
    pub(crate) fn mark(&self, model: &mut Model) {
        if let Some(name) = self.name() {
            model.supervision.mark_detachable(name.to_owned());
        }
        #[cfg(unix)]
        if let Some(path) = &self.socket {
            model.supervision.mark_connected_socket(path.clone());
        }
    }

    fn name(&self) -> Option<&str> {
        #[cfg(unix)]
        return self
            .slot
            .as_ref()
            .map(view_engine::sessions::SessionSlot::name);
        #[cfg(not(unix))]
        None
    }

    /// Prints the line `model` owes the shell, then, when the engine quit,
    /// waits up to `JOB_KILL_GRACE` for `server` to go, kills it when it is
    /// still the server on the session's socket, and removes its socket and
    /// pid file. A detach or a lost terminal keeps both. Called once the
    /// terminal is restored.
    pub(crate) fn finish(&self, model: &mut Model, leave: &EngineLeave, server: u32) {
        if let Some(note) = model.supervision.take_exit_note() {
            eprintln!("{note}");
        }
        #[cfg(unix)]
        if let (Some(slot), EngineLeave::Quit) = (&self.slot, leave) {
            slot.finish_quit(server, view_engine::process::JOB_KILL_GRACE);
        }
        #[cfg(not(unix))]
        let _ = (leave, server);
    }
}

/// The session's name: the one `--session` gave, else the working
/// directory's.
#[cfg(unix)]
fn session_name(named: Option<&str>, cwd: &std::path::Path) -> String {
    named.map_or_else(
        || view_engine::sessions::session_name_for(cwd),
        str::to_owned,
    )
}

/// Refuses a detachable session on Windows, which has no Unix socket for its
/// server to outlive view on.
fn refusal(windows: bool, detachable: bool) -> Result<()> {
    if windows && detachable {
        anyhow::bail!(WINDOWS_REFUSAL);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn windows_refuses_a_detachable_session_and_nothing_else() {
        let err = refusal(true, true).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Detachable sessions arrive with Windows support."
        );
        assert!(refusal(true, false).is_ok());
        assert!(refusal(false, true).is_ok());
        assert!(refusal(false, false).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn the_session_flag_names_the_session_else_the_working_directory() {
        let cwd = std::path::Path::new("/src/my notes");
        assert_eq!(session_name(Some("work"), cwd), "work");
        assert_eq!(session_name(None, cwd), "mynotes");
    }

    #[test]
    fn every_session_flag_meets_the_windows_refusal() {
        let parse = |argv: &[&str]| {
            #[derive(clap::Parser)]
            struct Flags {
                #[command(flatten)]
                sessions: SessionArgs,
            }
            <Flags as clap::Parser>::try_parse_from(argv.iter().copied())
                .unwrap()
                .sessions
        };
        for argv in [
            &["view", "--detachable"][..],
            &["view", "--session", "work"],
            &["view", "--connect"],
            &["view", "--connect", "notes"],
            &["view", "--list"],
            &["view", "--kill", "notes"],
        ] {
            let err = refusal(true, parse(argv).reach_sessions()).unwrap_err();
            assert_eq!(err.to_string(), WINDOWS_REFUSAL, "{argv:?}");
        }
        assert!(!parse(&["view"]).reach_sessions());
    }

    #[test]
    fn a_dashed_list_value_goes_back_to_the_editor_arguments() {
        let mut args = SessionArgs {
            list: Some(Some("-u".to_string())),
            ..SessionArgs::default()
        };
        let mut rest = vec![std::ffi::OsString::from("x")];
        args.return_dashed_values(&mut rest);
        assert_eq!(args.list, Some(None));
        assert_eq!(rest, ["-u", "x"]);
    }

    #[cfg(unix)]
    #[test]
    fn connect_value_with_a_slash_is_a_path() {
        assert_eq!(
            target(Some("/run/user/1000/nvim.123.0")),
            Ok(Target::Path("/run/user/1000/nvim.123.0"))
        );
        assert_eq!(target(Some("./a:b.sock")), Ok(Target::Path("./a:b.sock")));
        assert_eq!(target(Some("notes")), Ok(Target::Name("notes")));
        assert_eq!(target(None), Ok(Target::Only));
    }

    #[cfg(unix)]
    #[test]
    fn connect_value_host_colon_name_is_remote() {
        assert_eq!(
            target(Some("devbox:notes")),
            Ok(Target::Remote {
                host: "devbox",
                name: "notes"
            })
        );
        for half in ["devbox:", ":notes", ":"] {
            assert!(target(Some(half)).is_err(), "{half} was accepted");
        }
    }

    #[cfg(unix)]
    #[test]
    fn connect_with_no_value_and_two_sessions_lists_and_fails() {
        let two = [
            answering("notes", 41233, "~/notes", 1, 0),
            answering("work", 41510, "~/src", 0, 1),
        ];
        assert_eq!(
            only(&two),
            Err("2 sessions are running; name one:\n\
                 \x20 notes   pid 41233  ~/notes   1 unsaved   detached\n\
                 \x20 work    pid 41510  ~/src     0 unsaved   attached (1)"
                .to_owned())
        );
        assert_eq!(only(&two[..1]), Ok("notes".to_owned()));
        assert_eq!(
            only(&[]),
            Err("no sessions are running. Start one with view --detachable.".to_owned())
        );
    }

    /// The exact bytes `--list` prints for two sessions, one of them not
    /// answering.
    #[cfg(unix)]
    #[test]
    fn the_session_table_aligns_each_column_to_its_widest_cell() {
        let home = std::path::Path::new("/home/me");
        let rows = [
            answering(
                "notes",
                41233,
                &tilde(std::path::Path::new("/home/me/notes"), Some(home)),
                1,
                0,
            ),
            answering(
                "work",
                41510,
                &tilde(std::path::Path::new("/src"), Some(home)),
                12,
                3,
            ),
            silent("wedged-session", Some(7)),
            silent("lost", None),
        ];
        assert_eq!(
            aligned(&rows),
            "  notes            pid 41233  ~/notes   1 unsaved    detached\n\
             \x20 work             pid 41510  /src      12 unsaved   attached (3)\n\
             \x20 wedged-session   pid 7      not answering\n\
             \x20 lost             pid ?      not answering\n"
        );
        assert_eq!(tilde(home, Some(home)), "~");
        assert_eq!(
            tilde(std::path::Path::new("/home/meme"), Some(home)),
            "/home/meme"
        );
        assert_eq!(aligned(&[]), "");
    }

    #[test]
    fn a_home_behind_a_link_is_still_written_as_a_tilde() {
        let scratch = view_test_support::ScratchDir::new("sessions-tilde").unwrap();
        let real = scratch.path().join("real");
        std::fs::create_dir_all(real.join("notes")).unwrap();
        let link = scratch.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let real = std::fs::canonicalize(&real).unwrap();
        assert_eq!(tilde(&real.join("notes"), Some(&link)), "~/notes");
        assert_eq!(tilde(&real, Some(&link)), "~");
        assert_eq!(tilde(&link.join("notes"), Some(&link)), "~/notes");
    }

    #[test]
    fn a_default_session_is_placed_unchanged() {
        let placed =
            Session::place(EngineConfig::default(), &SessionArgs::default(), false).unwrap();
        assert_eq!(placed.as_ref().err(), None, "a default session was refused");
        let Ok((cfg, session)) = placed else {
            return;
        };
        #[cfg(unix)]
        assert!(cfg.session().is_none());
        let _ = cfg;
        assert_eq!(session.name(), None);
        let mut model = Model::default();
        session.mark(&mut model);
        assert_eq!(model.supervision.detachable_session(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_connect_returns_its_status() {
        let args = SessionArgs {
            connect: Some(Some("/view/no-such-dir/g.sock".to_owned())),
            ..SessionArgs::default()
        };
        let placed = Session::place(EngineConfig::default(), &args, false).unwrap();
        assert_eq!(placed.err(), Some(1));
    }
}
