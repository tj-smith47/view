//! Detachable sessions: where a session's server is placed before the spawn,
//! the running session a launch attaches to, the flags that list and stop
//! sessions, and what view owes the shell and the session directory when it
//! leaves.

use view_core::model::Model;
use view_core::msg::EngineLeave;
use view_engine::process::EngineConfig;

use crate::refusal::Refusal;

/// The refusal a detachable session meets where view cannot run one.
const WINDOWS_REFUSAL: &str = "detachable sessions arrive with Windows support";

/// view's flags for detachable sessions.
#[derive(clap::Args, Default)]
pub(crate) struct SessionArgs {
    /// Run the editor as a session, named after the working folder, that
    /// keeps running when view detaches from it or loses its terminal.
    #[arg(long)]
    pub(crate) detachable: bool,
    /// Run the editor as the detachable session NAME.
    #[arg(long, value_name = "NAME")]
    pub(crate) session: Option<String>,
    /// Attach to a running session: the only one when TARGET is left out,
    /// the session NAME, the editor on the socket PATH, the session NAME on
    /// HOST as `HOST:NAME`, or the only session on HOST as `HOST:`.
    #[arg(
        long,
        value_name = "TARGET",
        num_args = 0..=1,
        conflicts_with_all = ["detachable", "session", "list", "kill"]
    )]
    pub(crate) connect: Option<Option<String>>,
    /// List the sessions running on this host, or on HOST over ssh, and
    /// exit.
    #[arg(
        long,
        value_name = "HOST",
        num_args = 0..=1,
        conflicts_with_all = ["kill", "detachable", "session"]
    )]
    pub(crate) list: Option<Option<String>>,
    /// Stop the session NAME, or `HOST:NAME` on another host, and exit.
    ///
    /// Refused while the session holds unsaved changes.
    #[arg(
        long,
        value_name = "NAME",
        conflicts_with_all = ["detachable", "session"]
    )]
    pub(crate) kill: Option<String>,
    /// Discard unsaved changes and kill a server that does not answer, with
    /// --kill.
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

    /// The host `--connect HOST:NAME`, `--list HOST` or `--kill HOST:NAME`
    /// names, `None` for a session of this host.
    pub(crate) fn far_host(&self) -> Option<&str> {
        match (&self.connect, &self.list, &self.kill) {
            (Some(Some(value)), _, _) => {
                far(value).map(|(host, _)| host).or_else(|| far_only(value))
            }
            (_, _, Some(value)) => far(value).map(|(host, _)| host),
            (_, Some(Some(host)), _) => Some(host),
            _ => None,
        }
    }
}

/// `HOST:NAME` split at its last colon, since a name holds none and an
/// IPv6 host does, `None` for a value holding a `/` (a socket path) or no
/// colon, or leaving either side empty.
fn far(value: &str) -> Option<(&str, &str)> {
    let (host, name) = value.rsplit_once(':')?;
    (!value.contains('/') && !host.is_empty() && !name.is_empty()).then_some((host, name))
}

/// The host of a `--connect HOST:` value, which names the only session
/// running there.
fn far_only(value: &str) -> Option<&str> {
    value
        .strip_suffix(':')
        .filter(|host| !host.is_empty() && !value.contains('/'))
}

/// Runs `--list` or `--kill`, ahead of any engine and of the terminal, and
/// returns the exit code. `None` when neither was given. The listing goes
/// to stdout; a refusal, and either flag on Windows, which runs no
/// detachable session, exits through [`Refusal::exit`]. A host they name is
/// reached with `cfg`'s remote spec.
pub(crate) fn run_command(args: &SessionArgs, cfg: &EngineConfig) -> Option<i32> {
    if args.list.is_none() && args.kill.is_none() {
        return None;
    }
    match command(args, cfg) {
        Ok(out) => {
            print!("{out}");
            Some(0)
        }
        Err(refusal) => refusal.exit(),
    }
}

/// What `--list` or `--kill` prints.
fn command(args: &SessionArgs, cfg: &EngineConfig) -> Result<String, Refusal> {
    refusal(cfg!(windows), args.reach_sessions())?;
    #[cfg(unix)]
    let out = match (&args.list, &args.kill) {
        (Some(host), _) => list_command(host.is_some(), cfg)?,
        (None, Some(name)) => kill_command(name, args.force, cfg)?,
        (None, None) => String::new(),
    };
    #[cfg(not(unix))]
    let out = {
        let _ = cfg;
        String::new()
    };
    Ok(out)
}

/// What `--list` prints: a row per session, nothing when none runs; the
/// sessions of the host `cfg` names when `far`.
#[cfg(unix)]
fn list_command(far: bool, cfg: &EngineConfig) -> Result<String, String> {
    if far {
        let (home, listed, skipped) =
            view_engine::sessions::list_remote(cfg, view_engine::sessions::PROBE_WAIT)?;
        let mut out = aligned(&rows(&listed, Some(std::path::Path::new(&home))));
        out.push_str(&skipped_note(skipped));
        return Ok(out);
    }
    Ok(aligned(&rows(&running()?, std::env::home_dir().as_deref())))
}

/// The line a far list ends with when it left out `skipped` sessions whose
/// names a session name never holds, or nothing.
#[cfg(unix)]
fn skipped_note(skipped: usize) -> String {
    match skipped {
        0 => String::new(),
        1 => "1 far session was left out: its name holds characters a session name never holds\n".to_owned(),
        n => format!("{n} far sessions were left out: their names hold characters a session name never holds\n"),
    }
}

/// Stops the session `name`, or `HOST:NAME` on the host `cfg` names,
/// printing nothing when it stops.
#[cfg(unix)]
fn kill_command(name: &str, force: bool, cfg: &EngineConfig) -> Result<String, String> {
    use view_engine::sessions::PROBE_WAIT;
    let (host, stopped) = match far(name) {
        Some((host, far_name)) => (
            Some(host),
            view_engine::sessions::stop_remote(cfg, far_name, force, PROBE_WAIT)?,
        ),
        None => (
            None,
            view_engine::sessions::find(name)
                .map_err(|err| err.to_string())?
                .stop(force, PROBE_WAIT),
        ),
    };
    stopped
        .map(|()| String::new())
        .map_err(|err| stop_refusal(name, host, force, err))
}

/// The line a `--kill` of the session `name` that `err` left running
/// prints; `host` is the host a session on another host runs on.
#[cfg(unix)]
fn stop_refusal(
    name: &str,
    host: Option<&str>,
    force: bool,
    err: view_engine::sessions::StopError,
) -> String {
    use view_engine::sessions::StopError;
    match err {
        StopError::Unsaved(names) => format!(
            "session '{name}' has unsaved changes: {}. Use --force to discard them",
            // a buffer name can hold a line break, which the printer keeps
            names
                .iter()
                .map(|name| view_core::printable::clean(name))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        StopError::NotRunning => not_running(name),
        StopError::NotAnswering if force => {
            format!("session '{name}' does not answer and has no pid file to kill it by")
        }
        StopError::StillRunning if !force => {
            format!("session '{name}' is still running. Use --force to kill it")
        }
        StopError::NotAnswering => {
            format!("session '{name}' does not answer. Use --force to kill it")
        }
        StopError::Unconfirmed => format!(
            "session '{name}' does not answer, and {} cannot confirm which process serves it, \
             so nothing was killed",
            host.unwrap_or("its host")
        ),
        err => format!("session '{name}': {err}"),
    }
}

/// This host's sessions, as `view_engine::sessions::list` finds them.
#[cfg(unix)]
fn running() -> Result<Vec<view_engine::sessions::Listed>, String> {
    view_engine::sessions::list(view_engine::sessions::PROBE_WAIT).map_err(|err| err.to_string())
}

#[cfg(unix)]
fn not_running(name: &str) -> String {
    format!("no session '{name}' is running")
}

/// The slot of the session `name`, or the refusal naming how to open `name`
/// when it is a file here and no session can carry that name.
#[cfg(unix)]
fn no_such_session(
    name: &str,
    is_file: impl Fn(&str) -> bool,
) -> Result<view_engine::sessions::SessionSlot, String> {
    view_engine::sessions::find(name).map_err(|err| {
        if is_file(name) {
            not_a_session(name, true)
        } else {
            err.to_string()
        }
    })
}

/// The refusal for a `--connect NAME` no session answers to, naming the
/// command that opens `name` when it is a file here.
#[cfg(unix)]
fn not_a_session(name: &str, is_file: bool) -> String {
    if !is_file {
        return not_running(name);
    }
    format!(
        "{}, and {name} is a file here. Open it with view {}",
        not_running(name),
        crate::remote_target::local_word(name)
    )
}

/// What `--connect` was given.
#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum Target<'a> {
    /// No value: the only session running.
    Only,
    /// `HOST:`: the only session running on another host.
    RemoteOnly(&'a str),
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
    if let Some(host) = far_only(value) {
        return Ok(Target::RemoteOnly(host));
    }
    match far(value) {
        Some((host, name)) => Ok(Target::Remote { host, name }),
        None if !value.contains(':') => Ok(Target::Name(value)),
        None => Err(format!(
            "{value:?} is no session: give a session name, a socket path, HOST:NAME, \
             or HOST: for the only session on HOST"
        )),
    }
}

/// The name of the only session among `rows`, each led by its name, else
/// the refusal that lists them or says none runs.
#[cfg(unix)]
fn only(rows: &[Vec<String>]) -> Result<String, String> {
    only_started_by(rows, "view --detachable")
}

/// [`only`] for the sessions on `host`, each refusal naming that host.
#[cfg(unix)]
fn only_on(host: &str, rows: &[Vec<String>]) -> Result<String, String> {
    let start = format!(
        "view --remote {} --detachable",
        crate::remote_target::local_word(host)
    );
    only_started_by(rows, &start).map_err(|refusal| format!("on {host}: {refusal}"))
}

/// [`only`] with `start` as the command a refusal of no session names.
#[cfg(unix)]
fn only_started_by(rows: &[Vec<String>], start: &str) -> Result<String, String> {
    match rows {
        [] => Err(format!("no sessions are running. Start one with {start}")),
        [one] => Ok(one.first().cloned().unwrap_or_default()),
        many => Err(format!(
            "{} sessions are running; name one:\n{}",
            many.len(),
            aligned(many).trim_end_matches('\n')
        )),
    }
}

/// A row of the session table per session `listed` holds, `~` for `home`.
#[cfg(unix)]
fn rows(
    listed: &[view_engine::sessions::Listed],
    home: Option<&std::path::Path>,
) -> Vec<Vec<String>> {
    use view_engine::sessions::Status;
    let row = |one: &view_engine::sessions::Listed| match one.status() {
        Status::Answers(info) => answering(
            one.name(),
            info.pid(),
            &tilde(info.cwd(), home),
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
/// row's last cell is written as it is. Every cell has each character
/// `view_core::printable::withheld` names dropped, since a name or a
/// directory can come from another host.
#[cfg(unix)]
fn aligned(rows: &[Vec<String>]) -> String {
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| view_core::printable::clean(cell))
                .collect()
        })
        .collect();
    let mut widths = Vec::new();
    for row in &rows {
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
    for row in &rows {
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
    /// A session on another host: its `HOST:NAME` and the attach a respawn
    /// makes, which never starts a second far server.
    #[cfg(unix)]
    far: Option<(String, view_engine::process::AttachTarget)>,
    /// The name `--session` gave a session on another host that
    /// [`launch`](Self::launch) has yet to start, empty for the far
    /// directory's.
    #[cfg(unix)]
    far_base: Option<String>,
}

impl Session {
    /// Places the session `cfg` spawns: a default session returns `cfg`
    /// unchanged, and a detachable one is allocated under the name `named`,
    /// else the working directory's, and set on `cfg`.
    ///
    /// With `--connect`, the session or the socket it names is attached to
    /// in place of a spawn.
    ///
    /// # Errors
    ///
    /// On Windows when `detachable`, when the session directory or the name
    /// is refused, and when what `--connect` names cannot be attached to.
    pub(crate) fn place(
        cfg: EngineConfig,
        args: &SessionArgs,
        detachable: bool,
    ) -> Result<(EngineConfig, Self), Refusal> {
        refusal(cfg!(windows), detachable || args.reach_sessions())?;
        #[cfg(unix)]
        if let Some(value) = &args.connect {
            return Ok(Self::connect(cfg, value.as_deref())?);
        }
        if !detachable {
            return Ok((cfg, Self::default()));
        }
        #[cfg(unix)]
        if let Some(remote) = cfg.remote() {
            if let Some(name) = &args.session {
                view_engine::sessions::check_session_name(name)?;
            }
            progress(&format!("starting session on {}", remote.target));
            let far_base = Some(args.session.clone().unwrap_or_default());
            return Ok((
                cfg,
                Self {
                    far_base,
                    ..Self::default()
                },
            ));
        }
        Self::allocate(cfg, args.session.as_deref())
    }

    /// `cfg` attached to what `value` names. A session by name carries its
    /// slot, so it is marked, finished and respawned as one this view
    /// started; any other socket is attached as a guest.
    #[cfg(unix)]
    fn connect(cfg: EngineConfig, value: Option<&str>) -> Result<(EngineConfig, Self), String> {
        use view_engine::process::{AttachTarget, EngineAddr};
        use view_engine::sessions::{Status, PROBE_WAIT};
        let name = match target(value)? {
            Target::Only => only(&rows(&running()?, std::env::home_dir().as_deref()))?,
            Target::Name(name) => name.to_owned(),
            Target::Path(path) => {
                if view_engine::sessions::probe_at(std::path::Path::new(path), PROBE_WAIT).is_none()
                {
                    return Err(format!("no editor listens on {path}"));
                }
                let target = AttachTarget::new(EngineAddr::Socket(path.into()), true);
                let socket = Some(path.to_owned());
                return Ok((
                    cfg.with_connect(target),
                    Self {
                        socket,
                        ..Self::default()
                    },
                ));
            }
            Target::Remote { host, name } => return Self::connect_far(cfg, host, Some(name)),
            Target::RemoteOnly(host) => return Self::connect_far(cfg, host, None),
        };
        let is_file = |name: &str| std::path::Path::new(name).is_file();
        let slot = no_such_session(&name, is_file)?;
        match slot.probe(PROBE_WAIT) {
            None => {
                slot.sweep();
                return Err(not_a_session(&name, is_file(&name)));
            }
            Some(Status::Answers(_)) => {}
            Some(Status::Silent { .. }) => return Err(format!("session '{name}' does not answer")),
        }
        let target = AttachTarget::new(EngineAddr::Socket(slot.socket().to_path_buf()), true);
        let slot = Some(slot);
        Ok((
            cfg.with_connect(target),
            Self {
                slot,
                ..Self::default()
            },
        ))
    }

    /// `cfg` attached to the session `name` on `host`, the host `cfg`'s
    /// remote spec names, or to the only session there when `name` is
    /// `None`. The session is found by the far list and reached through a
    /// forward of its socket.
    #[cfg(unix)]
    fn connect_far(
        cfg: EngineConfig,
        host: &str,
        name: Option<&str>,
    ) -> Result<(EngineConfig, Self), String> {
        use view_engine::process::{AttachTarget, EngineAddr};
        use view_engine::sessions::{Status, PROBE_WAIT};
        if let Some(remote) = cfg.remote() {
            progress(&format!("reaching {}", remote.target));
        }
        let (home, listed, _) = view_engine::sessions::list_remote(&cfg, PROBE_WAIT)?;
        let name = match name {
            Some(name) => name.to_owned(),
            None => only_on(host, &rows(&listed, Some(std::path::Path::new(&home))))?,
        };
        let label = format!("{host}:{name}");
        let label = label.as_str();
        let Some(one) = listed.iter().find(|one| one.name() == name) else {
            return Err(not_running(label));
        };
        let (Status::Answers(_), Some(spec)) = (one.status(), cfg.remote()) else {
            return Err(format!("session '{label}' does not answer"));
        };
        let addr = EngineAddr::forwarded(spec.clone(), one.socket().to_path_buf());
        let target = AttachTarget::new(addr, true);
        let far = Some((label.to_owned(), target.clone()));
        Ok((
            cfg.with_connect(target),
            Self {
                far,
                ..Self::default()
            },
        ))
    }

    #[cfg(unix)]
    fn allocate(cfg: EngineConfig, named: Option<&str>) -> Result<(EngineConfig, Self), Refusal> {
        let cwd = std::env::current_dir().unwrap_or_default();
        let name = session_name(named, &cwd);
        let found = view_engine::sessions::find(&name);
        // a restart view could not attach to left its server waiting under
        // the name, and a launch under it gives that server its UI
        if found.is_ok_and(|slot| slot.waits_for_ui(view_engine::sessions::PROBE_WAIT)) {
            return Ok(Self::connect(cfg, Some(&name))?);
        }
        let slot = view_engine::sessions::allocate(&name)?;
        let cfg = cfg.with_session(slot.clone());
        let slot = Some(slot);
        Ok((
            cfg,
            Self {
                slot,
                ..Self::default()
            },
        ))
    }

    #[cfg(not(unix))]
    fn allocate(cfg: EngineConfig, _named: Option<&str>) -> Result<(EngineConfig, Self), Refusal> {
        Ok((cfg, Self::default()))
    }

    /// [`place`](Self::place), and a launch on another host whose ssh
    /// client is absent refused, each refusal exiting through
    /// [`Refusal::exit`].
    pub(crate) fn place_or_exit(
        cfg: EngineConfig,
        args: &SessionArgs,
        detachable: bool,
    ) -> (EngineConfig, Self) {
        let (cfg, session) = Self::place(cfg, args, detachable).unwrap_or_else(|r| r.exit());
        // ahead of `Term::init`: a session with no client to run has nothing
        // to show, and a refusal printed after the alternate screen has been
        // entered and left is a refusal the user watches flash past
        if let Some(remote) = cfg.remote() {
            if let Err(err) = crate::remote_guard::deny_absent_ssh(remote) {
                Refusal::from(err).exit();
            }
        }
        (cfg, session)
    }

    /// [`launch`](Self::launch), exiting with status 1 on a refusal, which
    /// is printed once `stderr` has handed fd 2 back to the terminal.
    #[cfg(unix)]
    pub(crate) fn launch_or_exit(
        &mut self,
        cfg: EngineConfig,
        remote: Option<&str>,
        stderr: &mut Option<view_tui::terminal::StderrGuard>,
    ) -> EngineConfig {
        match self.launch(cfg, remote) {
            Ok(cfg) => cfg,
            Err(why) => {
                drop(stderr.take());
                Refusal::from(why).exit()
            }
        }
    }

    /// Starts the session on another host that [`place`](Self::place)
    /// placed, through one ssh command, and returns `cfg` attaching to it;
    /// `remote` is `--remote`'s value, whose path names the session when
    /// `--session` did not. Any other `cfg` is returned unchanged. Runs once
    /// the spawn's geometry is known, since the far server is started with
    /// it.
    ///
    /// # Errors
    ///
    /// The one line naming the host and what is missing.
    #[cfg(unix)]
    pub(crate) fn launch(
        &mut self,
        cfg: EngineConfig,
        remote: Option<&str>,
    ) -> Result<EngineConfig, String> {
        if let Some(base) = self.far_base.take() {
            let hint =
                remote.and_then(|value| crate::remote_target::split_remote_target(value).path);
            let far = view_engine::sessions::launch_remote(&cfg, &base, hint.unwrap_or(""))?;
            let host = cfg
                .remote()
                .map(|spec| spec.target.clone())
                .unwrap_or_default();
            self.far = Some((format!("{host}:{}", far.name()), far.reattach()));
            return Ok(cfg.with_connect(far.started()));
        }
        Ok(cfg)
    }

    /// `cfg` for a respawn: a dead detachable session starts again under its
    /// own name, and one on another host is attached to again.
    pub(crate) fn carry(&self, cfg: EngineConfig) -> EngineConfig {
        #[cfg(unix)]
        if let Some((_, target)) = &self.far {
            return cfg.with_connect(target.clone());
        }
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
        return match &self.far {
            Some((name, _)) => Some(name),
            None => self
                .slot
                .as_ref()
                .map(view_engine::sessions::SessionSlot::name),
        };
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
            let note = format!("{note}{}", self.reattach_options());
            crate::refusal::say(&note);
        }
        #[cfg(unix)]
        if let (Some(slot), EngineLeave::Quit) = (&self.slot, leave) {
            slot.finish_quit(server, view_engine::process::JOB_KILL_GRACE);
        }
        #[cfg(not(unix))]
        let _ = (leave, server);
    }
}

impl Session {
    /// What a reattach to a session on another host repeats of the flags
    /// that reached it, each led by a space; empty for any other session.
    fn reattach_options(&self) -> String {
        #[cfg(unix)]
        if let Some((_, target)) = &self.far {
            if let view_engine::process::EngineAddr::Forwarded { remote, .. } = target.addr() {
                return reattach_options(remote);
            }
        }
        String::new()
    }
}

/// The flags `view --connect` needs to reach `remote` again: its port, its
/// ssh options and its far editor, each led by a space, a value holding
/// anything a shell would read quoted. An ssh option that can hold a
/// credential is shown as `KEY=...`, the way `view doctor` shows it, and
/// the note asks for its value again.
#[cfg(unix)]
fn reattach_options(remote: &view_engine::process::RemoteSpec) -> String {
    let quoted = crate::remote_target::shell_word;
    let mut out = String::new();
    if let Some(port) = remote.port {
        out.push_str(&format!(" --ssh-port {port}"));
    }
    let mut hidden = false;
    for opt in &remote.extra_ssh_opts {
        let masked = crate::remote_target::masked_ssh_opt(opt);
        hidden |= masked.is_some();
        out.push_str(&format!(
            " --ssh-opt {}",
            quoted(masked.as_deref().unwrap_or(opt))
        ));
    }
    if remote.remote_nvim_bin != view_engine::process::RemoteSpec::new("").remote_nvim_bin {
        out.push_str(&format!(" --nvim-bin {}", quoted(&remote.remote_nvim_bin)));
    }
    if hidden {
        out.push_str(", giving each option shown as KEY=... its value again");
    }
    out
}

/// Writes `view: <line>` to stderr when it is a terminal, ahead of an ssh
/// connection a person would otherwise wait through before any screen.
#[cfg(unix)]
fn progress(line: &str) {
    if std::io::IsTerminal::is_terminal(&std::io::stderr()) {
        crate::refusal::say(line);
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
fn refusal(windows: bool, detachable: bool) -> Result<(), Refusal> {
    if windows && detachable {
        return Err(WINDOWS_REFUSAL.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_far_list_says_how_many_sessions_it_left_out() {
        assert_eq!(skipped_note(0), "");
        assert!(skipped_note(1).starts_with("1 far session was left out:"));
        assert!(skipped_note(3).starts_with("3 far sessions were left out:"));
        assert_eq!(skipped_note(3).lines().count(), 1);
    }

    #[test]
    fn windows_refuses_a_detachable_session_and_nothing_else() {
        let err = refusal(true, true).unwrap_err();
        assert_eq!(
            err.line(),
            "view: detachable sessions arrive with Windows support"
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

    /// A remote default session reaches the spawn exactly as it was
    /// configured: no session, no attach, no ssh run ahead of it.
    #[cfg(unix)]
    #[test]
    fn a_remote_default_session_is_placed_and_launched_unchanged() {
        let spec = view_engine::process::RemoteSpec::new("devbox")
            .with_ssh_bin("/view/no-such-ssh")
            .with_port(2222);
        let configured = || {
            EngineConfig::default()
                .with_remote(spec.clone())
                .with_arg("notes.md")
                .with_env("LANG", "C")
                .with_late_attach(80, 24)
        };
        let (cfg, mut session) = Session::place(configured(), &SessionArgs::default(), false)
            .ok()
            .expect("a remote default session was refused");
        let cfg = session.launch(cfg, Some("devbox:notes.md")).unwrap();
        let want = configured();
        assert_eq!(cfg.remote(), want.remote());
        assert_eq!(cfg.extra_args, want.extra_args);
        assert_eq!(cfg.env_plan(), want.env_plan());
        assert_eq!(cfg.late_attach(), want.late_attach());
        assert!(cfg.session().is_none());
        assert!(session.name().is_none(), "a default session was named");
        assert!(session.carry(configured()).session().is_none());
    }

    /// A remote `--session` name is held to a local one's rule before any
    /// ssh runs, since the far script builds paths from it.
    #[cfg(unix)]
    #[test]
    fn a_remote_session_name_outside_the_name_characters_is_refused_before_ssh() {
        let spec =
            view_engine::process::RemoteSpec::new("devbox").with_ssh_bin("/view/no-such-ssh");
        for name in ["../x", "a b", "x\ny", "", "-x"] {
            let args = SessionArgs {
                session: Some(name.to_owned()),
                ..SessionArgs::default()
            };
            let cfg = EngineConfig::default().with_remote(spec.clone());
            let refused = Session::place(cfg, &args, true).err();
            assert_eq!(
                refused.map(|refused| refused.line()),
                Some(format!(
                    "view: {name:?} is not a session name: use letters, digits, '.', '_' and \
                     '-', with no '-' first"
                ))
            );
        }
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
            &["view", "--connect", "devbox:work"],
            &["view", "--list", "devbox"],
            &["view", "--kill", "devbox:work"],
        ] {
            let err = refusal(true, parse(argv).reach_sessions()).unwrap_err();
            assert_eq!(err.line(), format!("view: {WINDOWS_REFUSAL}"), "{argv:?}");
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
        assert_eq!(
            target(Some("[::1]:work")),
            Ok(Target::Remote {
                host: "[::1]",
                name: "work"
            })
        );
        for half in [":notes", ":"] {
            assert!(target(Some(half)).is_err(), "{half} was accepted");
        }
    }

    #[cfg(unix)]
    #[test]
    fn connect_value_host_colon_is_the_only_session_there() {
        assert_eq!(target(Some("devbox:")), Ok(Target::RemoteOnly("devbox")));
        assert_eq!(target(Some("[::1]:")), Ok(Target::RemoteOnly("[::1]")));
        let mut args = SessionArgs {
            connect: Some(Some("devbox:".to_owned())),
            ..SessionArgs::default()
        };
        assert_eq!(args.far_host(), Some("devbox"));
        args.connect = None;
        args.kill = Some("devbox:".to_owned());
        assert_eq!(args.far_host(), None, "a kill names its session");
    }

    #[cfg(unix)]
    #[test]
    fn a_connect_name_that_is_a_file_here_says_how_to_open_it() {
        assert_eq!(not_a_session("notes.md", false), not_running("notes.md"));
        assert_eq!(
            not_a_session("notes.md", true),
            format!(
                "no session 'notes.md' is running, and notes.md is a file here. \
                 Open it with view {}",
                crate::remote_target::local_word("notes.md")
            )
        );
    }

    /// A file whose name no session can carry, a space in it, gets the same
    /// hint, ahead of the refusal of the name.
    #[cfg(unix)]
    #[test]
    fn a_file_name_no_session_can_carry_says_how_to_open_it() {
        let refused = no_such_session("my notes.md", |_| true).unwrap_err();
        assert_eq!(refused, not_a_session("my notes.md", true));
        let refused = no_such_session("my notes.md", |_| false).unwrap_err();
        assert!(refused.contains("my notes.md"), "{refused}");
        assert!(!refused.contains("is a file here"), "{refused}");
    }

    /// `--connect HOST:` names the command that starts a session there when
    /// none runs, and lists the ones running when there are several.
    #[cfg(unix)]
    #[test]
    fn connect_to_the_only_session_on_a_host_names_that_host() {
        assert_eq!(
            only_on("devbox", &[]),
            Err("on devbox: no sessions are running. Start one with \
                 view --remote devbox --detachable"
                .to_owned())
        );
        let two = [
            answering("notes", 41233, "~/notes", 1, 0),
            answering("work", 41510, "~/src", 0, 1),
        ];
        let refused = only_on("devbox", &two).unwrap_err();
        assert!(
            refused.starts_with("on devbox: 2 sessions are running; name one:\n"),
            "{refused}"
        );
        assert!(
            refused.contains("notes") && refused.contains("work"),
            "{refused}"
        );
        assert_eq!(only_on("devbox", &two[..1]), Ok("notes".to_owned()));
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
            Err("no sessions are running. Start one with view --detachable".to_owned())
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

    #[cfg(unix)]
    const HOSTILE: [&str; 3] = ["\x1b]52;c;QQ==\x07", "\x1b[2;5H", "\u{202e}"];

    #[cfg(unix)]
    fn printed_clean(text: &str) -> bool {
        !text.contains(['\x1b', '\x07', '\u{202e}'])
    }

    /// A far listing's name and directory, and a local directory, print
    /// with no escape and no reordering.
    #[cfg(unix)]
    #[test]
    fn a_listed_cell_prints_no_escape_and_no_reordering() {
        let home = std::path::Path::new("/home/me");
        for hostile in HOSTILE {
            let cwd = format!("/home/me/x{hostile}y");
            let rows = [
                answering(
                    &format!("far{hostile}"),
                    7,
                    &tilde(std::path::Path::new(&cwd), Some(home)),
                    0,
                    0,
                ),
                silent(&format!("lost{hostile}"), None),
            ];
            let out = aligned(&rows);
            assert!(printed_clean(&out), "{out:?}");
            assert!(out.contains("~/x"), "{out:?}");
            let refused = only(&rows).err().unwrap();
            assert!(printed_clean(&Refusal::from(refused).line()));
        }
    }

    /// An unsaved buffer's name prints with no escape, no reordering and no
    /// line of its own.
    #[cfg(unix)]
    #[test]
    fn an_unsaved_buffer_name_prints_no_escape_and_no_reordering() {
        use view_engine::sessions::StopError;
        for hostile in HOSTILE {
            let names = vec![format!("a{hostile}b"), format!("c\nview: forged{hostile}")];
            let line =
                Refusal::from(stop_refusal("work", None, false, StopError::Unsaved(names))).line();
            assert!(printed_clean(&line) && !line.contains('\n'), "{line:?}");
        }
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
    #[test]
    fn a_forced_far_kill_the_host_cannot_confirm_names_the_host() {
        use view_engine::sessions::StopError;
        assert_eq!(
            stop_refusal("devbox:work", Some("devbox"), true, StopError::Unconfirmed),
            "session 'devbox:work' does not answer, and devbox cannot confirm which process \
             serves it, so nothing was killed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_reattach_repeats_the_ssh_options_and_the_far_editor() {
        let spec = view_engine::process::RemoteSpec::new("devbox")
            .with_port(2222)
            .with_ssh_opt("ProxyJump bastion")
            .with_remote_nvim_bin("/opt/nvim/bin/nvim");
        assert_eq!(
            reattach_options(&spec),
            " --ssh-port 2222 --ssh-opt 'ProxyJump bastion' --nvim-bin /opt/nvim/bin/nvim"
        );
        assert_eq!(
            reattach_options(&view_engine::process::RemoteSpec::new("devbox")),
            ""
        );
        let quoted = view_engine::process::RemoteSpec::new("devbox").with_ssh_opt("User=o'neil");
        assert_eq!(reattach_options(&quoted), r" --ssh-opt 'User=o'\''neil'");
    }

    /// An ssh option that runs a command can carry a credential, so the
    /// note names its key alone and asks for the value again.
    #[cfg(unix)]
    #[test]
    fn a_reattach_never_prints_the_value_of_an_option_that_runs_a_command() {
        let spec = view_engine::process::RemoteSpec::new("devbox")
            .with_ssh_opt("ProxyCommand=ssh -W %h:%p jump --token s3cret")
            .with_ssh_opt("ProxyJump bastion");
        let options = reattach_options(&spec);
        assert_eq!(
            options,
            " --ssh-opt ProxyCommand=... --ssh-opt 'ProxyJump bastion', giving each option \
             shown as KEY=... its value again"
        );
        assert!(!options.contains("s3cret"), "{options}");
        let line = crate::refusal::Refusal::from(format!(
            "detached from session 'work'; reattach with view --connect work{options}"
        ))
        .line();
        assert!(!line.contains("s3cret") && !line.contains("jump"), "{line}");
    }

    #[test]
    fn a_default_session_is_placed_unchanged() {
        let (cfg, session) =
            Session::place(EngineConfig::default(), &SessionArgs::default(), false)
                .ok()
                .expect("a default session was refused");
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
    fn a_refused_connect_is_one_view_line() {
        let refused = |value: &str| {
            let args = SessionArgs {
                connect: Some(Some(value.to_owned())),
                ..SessionArgs::default()
            };
            Session::place(EngineConfig::default(), &args, false)
                .err()
                .map(|refused| refused.line())
        };
        assert_eq!(
            refused("/view/no-such-dir/g.sock").as_deref(),
            Some("view: no editor listens on /view/no-such-dir/g.sock")
        );
        assert_eq!(
            refused(":notes").as_deref(),
            Some(
                "view: \":notes\" is no session: give a session name, a socket path, \
                 HOST:NAME, or HOST: for the only session on HOST"
            )
        );
    }

    /// Every refusal of a session flag leaves through [`Refusal::exit`]:
    /// the production code here names no `anyhow` item a refusal could be
    /// raised as, exits nowhere itself, and writes to stderr only through
    /// the shell printer.
    #[test]
    fn every_refusal_leaves_through_the_one_printer() {
        let source = include_str!("sessions.rs");
        let production = source
            .split("\n#[cfg(test)]\nmod tests")
            .next()
            .unwrap_or(source);
        assert!(
            !production.contains("anyhow::") && !production.contains("bail!"),
            "a refusal raised through anyhow reaches main's `Error:` report"
        );
        assert_eq!(production.matches("process::exit(").count(), 0);
        assert_eq!(production.matches("eprint!(").count(), 0);
        assert_eq!(production.matches("eprintln!(").count(), 0);
    }
}
