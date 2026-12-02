//! Detachable sessions: where a session's server is placed before the spawn,
//! and what view owes the shell and the session directory when it leaves.

use anyhow::Result;
use view_core::model::Model;
use view_core::msg::EngineLeave;
use view_engine::process::EngineConfig;

/// The refusal a detachable session meets where view cannot run one.
const WINDOWS_REFUSAL: &str = "Detachable sessions arrive with Windows support.";

/// The detachable session this view runs, empty for a default one.
#[derive(Clone, Default)]
pub(crate) struct Session {
    #[cfg(unix)]
    slot: Option<view_engine::sessions::SessionSlot>,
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
    pub(crate) fn place(
        cfg: EngineConfig,
        named: Option<&str>,
        detachable: bool,
    ) -> Result<(EngineConfig, Self)> {
        refusal(cfg!(windows), detachable)?;
        if !detachable {
            return Ok((cfg, Self::default()));
        }
        Self::allocate(cfg, named)
    }

    #[cfg(unix)]
    fn allocate(cfg: EngineConfig, named: Option<&str>) -> Result<(EngineConfig, Self)> {
        let cwd = std::env::current_dir().unwrap_or_default();
        let name = session_name(named, &cwd);
        let slot = view_engine::sessions::allocate(&name)?;
        Ok((cfg.with_session(slot.clone()), Self { slot: Some(slot) }))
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
    fn a_default_session_is_placed_unchanged() {
        let (cfg, session) = Session::place(EngineConfig::default(), None, false).unwrap();
        #[cfg(unix)]
        assert!(cfg.session().is_none());
        let _ = cfg;
        assert_eq!(session.name(), None);
        let mut model = Model::default();
        session.mark(&mut model);
        assert_eq!(model.supervision.detachable_session(), None);
    }
}
