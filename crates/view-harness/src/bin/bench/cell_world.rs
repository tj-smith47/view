//! Hermetic per-cell scratch worlds: `CellWorld`/`SideSetup`, the settle
//! bound, and the two spawn-spec builders every row in this crate's bench
//! binary composes from. Split out of bench.rs -- not because this unit
//! needs a unix-only mechanism like `taps_rows.rs`/`remote_rows.rs` do, but
//! because bench.rs sits at its own god-file ceiling with no headroom left
//! for the next row this matrix grows, and this is the largest cohesive
//! unit that moves cleanly: every row driver already reaches these names
//! through `use super::*;`, so pulling them one level down costs no call
//! site a rewrite.

use super::*;

/// Hermetic scratch world for one cell run: per-side XDG homes, scratch
/// files, and sockets, removed on drop.
pub(crate) struct CellWorld {
    pub(crate) hermetic_dir: PathBuf,
    /// Whether every side resolved from here records the session.
    dvr: bool,
}

impl Drop for CellWorld {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.hermetic_dir);
    }
}

/// One side's resolved spawn inputs.
pub(crate) struct SideSetup {
    pub(crate) env: Vec<(OsString, OsString)>,
    pub(crate) cwd: PathBuf,
    pub(crate) scratch_file: PathBuf,
}

impl CellWorld {
    pub(crate) fn create(fixture: &str) -> Result<Self> {
        let id = format!(
            "{}-{}",
            std::process::id(),
            SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let hermetic_dir = scratch_root().join(format!("view-bench-{id}"));
        std::fs::create_dir_all(&hermetic_dir)
            .with_context(|| format!("creating {}", hermetic_dir.display()))?;
        let world = Self {
            hermetic_dir,
            dvr: false,
        };

        let fixture_dir = fixture_source_dir(fixture)?;
        if !fixture_dir.join("nvim").join("init.lua").exists() {
            bail!(
                "fixture {fixture:?} has no {}/nvim/init.lua",
                fixture_dir.display()
            );
        }
        Ok(world)
    }

    /// Turns the session recording on for every side resolved after this,
    /// by appending `[dvr] enabled = true` to that side's copy of the
    /// fixture's `view.toml`.
    pub(crate) fn enable_dvr(&mut self) {
        self.dvr = true;
    }

    /// Resolves one side's hermetic environment: a private copy of the
    /// fixture config (a plugin manager may rewrite its own lockfile in
    /// place), private state/cache homes, and a data home pointed at the
    /// shared lockfile-keyed plugin cache so both sides (and the compat
    /// harness) reuse one plugin install instead of cloning per run.
    ///
    /// The four directories are all this resolves. Every environment
    /// variable that redirects an editor's configuration from outside them
    /// (`$NVIM_APPNAME` voids the config directory below even after it is
    /// pointed at the fixture, `$VIMINIT` runs host commands inside the
    /// measured process) is dropped by `PtySession::spawn_configured`,
    /// which every spawn on both sides of a pair goes through.
    pub(crate) fn side(&self, fixture: &str, side_tag: &str) -> Result<SideSetup> {
        let side_dir = self.hermetic_dir.join(side_tag);
        std::fs::create_dir_all(&side_dir)
            .with_context(|| format!("creating {}", side_dir.display()))?;
        let fixture_dir = fixture_source_dir(fixture)?;

        let xdg_config_home = side_dir.join("xdg_config_home");
        copy_dir_recursive(&fixture_dir, &xdg_config_home)
            .with_context(|| format!("copying fixture {fixture:?} for the {side_tag} side"))?;
        if self.dvr {
            append_dvr_table(&xdg_config_home.join("view"))?;
        }

        let lockfile_path = fixture_dir.join("nvim").join("lazy-lock.json");
        let xdg_data_home = if lockfile_path.exists() {
            let bytes = std::fs::read(&lockfile_path)
                .with_context(|| format!("reading {}", lockfile_path.display()))?;
            cache_root().join(lockfile_cache_key(&bytes))
        } else {
            side_dir.join("xdg_data_home")
        };

        let sock = side_dir.join("compat.sock");
        let env: Vec<(OsString, OsString)> = [
            ("XDG_CONFIG_HOME", xdg_config_home.as_os_str()),
            ("XDG_DATA_HOME", xdg_data_home.as_os_str()),
            (
                "XDG_STATE_HOME",
                side_dir.join("xdg_state_home").as_os_str(),
            ),
            (
                "XDG_CACHE_HOME",
                side_dir.join("xdg_cache_home").as_os_str(),
            ),
            ("VIEW_COMPAT_SOCK", sock.as_os_str()),
            ("TERM", "xterm-256color".as_ref()),
            // the only input to view's truecolor bit, and `Tier::Full` --
            // the tier the budget rows name -- requires it, so a session
            // without it measures a child that never reached the stated
            // condition. Today only the sync bit changes emitted bytes, so
            // this costs nothing measurable; it is set now because the
            // alternative is a bench that starts measuring the cheap path
            // silently on the day theming consumes the bit. Set on both
            // sides of a pair, because the two arms must face one terminal
            ("COLORTERM", "truecolor".as_ref()),
        ]
        .into_iter()
        .map(|(k, v)| (OsString::from(k), v.to_os_string()))
        .collect();

        Ok(SideSetup {
            env,
            cwd: side_dir.clone(),
            scratch_file: side_dir.join("scratch.txt"),
        })
    }
}

// The AI rows are unix-only (they sample through the tap channel), and so
// is the session driver this arming shares its progress path with, so a
// windows build compiles the bench binary with the arming absent rather
// than with a reference it cannot resolve.
#[cfg(unix)]
impl SideSetup {
    /// Turns the agent panel on for this side and points it at `agent`,
    /// by appending an `[ai]` table to the fixture copy this side already
    /// reads. The fixture itself is left alone: every other cell measures
    /// an editor with no agent in it, and a fixture that carried one would
    /// change what those rows measure.
    ///
    /// The trailing argument is the stub fixture's progress path, resolved
    /// by the same function the row's driver reads it back through
    /// (`ai_session::progress_path`); the empty arguments before it are the
    /// fixture's other argument slots, which this row wants none of.
    ///
    /// # Errors
    ///
    /// Returns an error when the copied fixture has no `view.toml` to
    /// extend -- an AI row against a fixture that never configured view is
    /// a row measuring the default agent, which is the real one.
    pub(crate) fn enable_ai_agent(&self, agent: &Path) -> Result<()> {
        let config = self
            .cwd
            .join("xdg_config_home")
            .join("view")
            .join("view.toml");
        ensure!(
            config.exists(),
            "{} has no view.toml for the AI rows to enable the agent in",
            config.display()
        );
        let mut existing = std::fs::read_to_string(&config)
            .with_context(|| format!("reading {}", config.display()))?;
        let progress = view_bench::scenarios::ai_session::progress_path(&self.cwd);
        existing.push_str(&format!(
            "\n[ai]\nenabled = true\nagent = [{:?}, \"\", \"\", \"\", \"\", {:?}]\n",
            agent.to_string_lossy(),
            progress.to_string_lossy()
        ));
        std::fs::write(&config, existing)
            .with_context(|| format!("writing {}", config.display()))?;
        Ok(())
    }
}

#[cfg(unix)]
impl SideSetup {
    /// Puts a video tile on this side: appends the tile's config to the
    /// fixture copy this side reads and turns view's stub frame producer on
    /// in its environment. The fixture itself is left alone, for the reason
    /// [`SideSetup::enable_ai_agent`] gives.
    ///
    /// # Errors
    ///
    /// Returns an error when the copied fixture has no `view.toml` to
    /// extend, or it cannot be written.
    pub(crate) fn enable_live_tile(&mut self) -> Result<()> {
        use view_bench::scenarios::live_tile;
        let config = self
            .cwd
            .join("xdg_config_home")
            .join("view")
            .join("view.toml");
        ensure!(
            config.exists(),
            "{} has no view.toml for the live-tile rows to put the tile in",
            config.display()
        );
        let mut existing = std::fs::read_to_string(&config)
            .with_context(|| format!("reading {}", config.display()))?;
        existing.push_str(live_tile::TILE_CONFIG);
        std::fs::write(&config, existing)
            .with_context(|| format!("writing {}", config.display()))?;
        self.env.push((
            OsString::from(live_tile::STUB_FPS_VAR),
            OsString::from(live_tile::STUB_FPS.to_string()),
        ));
        Ok(())
    }
}

/// Settle bound before sampling starts: the plugin-carrying fixtures'
/// first-ever run may clone plugins into the shared cache, which dwarfs
/// any paint settle; a warm cache settles in a couple of seconds.
pub(crate) fn settle_deadline(fixture: &str) -> Duration {
    if matches!(fixture, "heavy" | USER_FIXTURE) {
        Duration::from_secs(300)
    } else {
        Duration::from_secs(30)
    }
}

/// Appends `[dvr] enabled = true` to the `view.toml` under `view_dir`,
/// creating both when the fixture configured no view.
fn append_dvr_table(view_dir: &Path) -> Result<()> {
    use std::io::Write as _;
    std::fs::create_dir_all(view_dir)
        .with_context(|| format!("creating {}", view_dir.display()))?;
    let config = view_dir.join("view.toml");
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&config)
        .and_then(|mut file| file.write_all(b"\n[dvr]\nenabled = true\n"))
        .with_context(|| format!("appending [dvr] to {}", config.display()))
}

/// Builds the view-side spawn spec against one resolved side setup; the
/// engine binary is always passed explicitly so both halves of a pair
/// exercise the same pin-verified nvim.
///
/// Nothing here strips the measured editor down: the fixture config is the
/// subject of the measurement, and `view` spawns its engine through
/// `EngineConfig::default` precisely so that config survives into it. An
/// argument such as `--clean` added on either side, or an isolated engine
/// config swapped in below `view`, would measure a plugin-free editor
/// against baselines recorded with the fixture's full plugin set, report it
/// as a large improvement, and gate green.
///
/// `--nvim-bin` must precede the scratch-file positional: view's CLI
/// forwards every token after the first positional to nvim verbatim
/// (`trailing_var_arg`), so the reverse order hands `--nvim-bin <path>` to
/// nvim itself, which exits on the unknown flag and fails every cell at
/// engine attach.
pub(crate) fn view_spec_from(side: SideSetup, bins: EditorBins<'_>) -> SpawnSpec {
    SpawnSpec {
        program: bins.view.to_path_buf(),
        args: vec![
            OsString::from("--nvim-bin"),
            bins.nvim.as_os_str().to_os_string(),
            side.scratch_file.into_os_string(),
        ],
        env: side.env,
        cwd: Some(side.cwd),
        measured_program: None,
    }
}

/// Builds a bare-nvim spawn spec against one resolved side setup.
pub(crate) fn nvim_spec_from(side: SideSetup, nvim_bin: &Path) -> SpawnSpec {
    SpawnSpec {
        program: nvim_bin.to_path_buf(),
        args: vec![side.scratch_file.into_os_string()],
        env: side.env,
        cwd: Some(side.cwd),
        measured_program: None,
    }
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    /// The agent writes its progress file and the row's driver reads it:
    /// two processes agreeing on one path only because both resolve it
    /// through `ai_session::progress_path`. A spawn that named a different
    /// one -- or none, leaving the fixture to pick the watched root -- is
    /// what this catches.
    #[test]
    fn the_armed_agent_is_told_the_progress_path_the_driver_reads() {
        let dir = view_test_support::ScratchDir::new("bench-arm-agent").unwrap();
        let cwd = dir.path().join("view");
        std::fs::create_dir_all(cwd.join("xdg_config_home").join("view")).unwrap();
        let config = cwd.join("xdg_config_home").join("view").join("view.toml");
        std::fs::write(&config, "[ui]\n").unwrap();
        let side = SideSetup {
            env: Vec::new(),
            cwd: cwd.clone(),
            scratch_file: cwd.join("scratch.txt"),
        };

        side.enable_ai_agent(Path::new("/nowhere/view-ai-stub-agent"))
            .unwrap();

        let written = std::fs::read_to_string(&config).unwrap();
        let table: toml::Value = written.parse().unwrap();
        let agent = table["ai"]["agent"].as_array().unwrap();
        let progress = view_bench::scenarios::ai_session::progress_path(&cwd);
        assert_eq!(
            agent.last().and_then(toml::Value::as_str),
            Some(progress.to_string_lossy().as_ref()),
            "the fifth argument is the driver's progress path: {written}"
        );
        assert_eq!(agent.len(), 6, "the path lands in the fixture's fifth slot");
    }

    /// The live-tile rows measure a video playing beside the editor only
    /// while the view side resolves media into a tile in a window of its
    /// own and hands view the stub producer's rate.
    #[test]
    fn a_live_tile_cell_hands_the_view_side_a_windowed_tile_and_the_stub() {
        use view_core::native::geometry::{Anchor, NativeSurface, SurfacePlacement};
        let fixtures: Vec<&str> = MATRIX
            .iter()
            .filter(|(scenario, _)| scenario.starts_with("live_tile"))
            .map(|(_, fixture)| *fixture)
            .collect();
        assert_eq!(fixtures, ["minimal", "minimal"], "{fixtures:?}");
        let world = CellWorld::create("minimal").unwrap();
        let mut side = world.side("minimal", "view").unwrap();
        side.enable_live_tile().unwrap();
        let config = side
            .cwd
            .join("xdg_config_home")
            .join("view")
            .join("view.toml");
        let file = view_native::config::ViewConfig::load(Some(&config)).unwrap();
        let env = |name: &str| {
            side.env
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.to_string_lossy().into_owned())
        };
        assert_eq!(
            env(view_bench::scenarios::live_tile::STUB_FPS_VAR).as_deref(),
            Some("30")
        );
        let flags = view_native::config::Overrides::default();
        let resolved = view_native::config::resolve_with(&file, &flags, &env);
        assert!(resolved.media.enabled);
        assert_eq!(
            resolved.media.mode,
            view_core::native::open::MediaMode::Pane
        );
        let media = &resolved.surfaces[NativeSurface::Media.index()];
        assert_eq!(media.placement, SurfacePlacement::Windowed);
        assert_eq!(media.anchor, Anchor::Right);
    }

    /// The DVR rows measure a recording session only while the config the
    /// view side reads, layered the way view layers it, turns the recording
    /// on. A table view refuses, or a `VIEW_DVR_*` variable the side hands
    /// the child, leaves the recording off and the row measures the plain
    /// path under the DVR's name.
    #[test]
    fn a_dvr_cell_hands_the_view_side_a_config_that_records() {
        let rows: Vec<(&str, &str)> = MATRIX
            .iter()
            .chain(DIAGNOSTIC_MATRIX)
            .filter(|(scenario, _)| scenario.starts_with("dvr_"))
            .copied()
            .collect();
        let mut scenarios: Vec<&str> = rows.iter().map(|(scenario, _)| *scenario).collect();
        scenarios.sort_unstable();
        assert_eq!(
            scenarios,
            ["dvr_input", "dvr_scroll"],
            "the matrix holds one row each of dvr_input and dvr_scroll; \
             these are its DVR rows: {rows:?}"
        );
        for (_, fixture) in rows {
            let mut world = CellWorld::create(fixture).unwrap();
            world.enable_dvr();
            let side = world.side(fixture, "view").unwrap();
            let config = side
                .cwd
                .join("xdg_config_home")
                .join("view")
                .join("view.toml");
            let written = std::fs::read_to_string(&config).unwrap();
            let table: toml::Value = written.parse().unwrap();
            assert_eq!(
                table.get("dvr").and_then(|dvr| dvr.get("enabled")),
                Some(&toml::Value::Boolean(true)),
                "{fixture}: no `[dvr] enabled = true` in {written}"
            );
            let file = view_native::config::ViewConfig::load(Some(&config)).unwrap();
            // the child sees the side's variables and, of the host's, only
            // the ones the hermetic spawn lets through
            let env = |name: &str| {
                let host = || {
                    view_engine::env::is_hermetic_passthrough(name.as_ref())
                        .then(|| std::env::var(name).ok())
                        .flatten()
                };
                side.env
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.to_string_lossy().into_owned())
                    .or_else(host)
            };
            // the bench passes view no flag that reaches `[dvr]`
            let flags = view_native::config::Overrides::default();
            let resolved = view_native::config::resolve_with(&file, &flags, &env);
            assert!(
                resolved.tables.dvr.enabled,
                "{fixture}: view resolves the recording off"
            );
        }
    }
}
