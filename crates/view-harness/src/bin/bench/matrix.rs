//! The matrix's cell tables: every cell `--all` runs, the classes a
//! scoped cell runs on, and the diagnostic cells only a named pair runs.

use view_harness::fixture::USER_FIXTURE;

/// Every measurable cell of the matrix, in run order.
pub(crate) const MATRIX: &[(&str, &str)] = &[
    ("echo", "minimal"),
    ("echo", "heavy"),
    // the leg the typing bound is stated on: a felt bound is a bound
    // under the config a person runs, and the two fixtures above are
    // bench configs (`budgets::UNPAIRED_FELT` names the only rows exempt
    // from that, and none of them is here)
    ("echo", USER_FIXTURE),
    ("echo_speculated", "minimal"),
    ("echo_speculated", USER_FIXTURE),
    ("echo_control", "minimal"),
    ("echo_control", "heavy"),
    ("scroll", "minimal"),
    ("scroll", "heavy"),
    ("scroll", USER_FIXTURE),
    ("first_paint", "minimal"),
    ("first_paint", "heavy"),
    // the login-shaped third leg: the same plugin set as `heavy`, loaded
    // the way a real config loads it (see `fixture::USER_FIXTURE`). Cold
    // absolutes gate on a controlled class and record everywhere else, so
    // adding it arms a bar on the classes that can witness one without
    // turning a shared runner's spread into a red gate
    ("first_paint", USER_FIXTURE),
    // the screen after that one: the frame a real config's own VimEnter
    // opens, which is where the grid hold, the attach order and the
    // takeover's place on the critical path all show up. Its config comes
    // from the fixture plus a planted VimEnter autocommand, so the row
    // needs no fixture of its own. The felt bound is stated on the
    // login-shaped leg -- a launch is a launch of the editor a person
    // starts -- and the plugin-free leg beside it holds the config
    // constant at nothing, which is what leaves view's own attach and
    // takeover alone in the delta
    ("startup", "minimal"),
    ("startup", USER_FIXTURE),
    // the same settled screen reached by `view --connect` to a running
    // session, paired with `nvim --remote-ui` against a headless server on
    // the same config
    ("reattach", USER_FIXTURE),
    ("memory", "minimal"),
    ("remote_memory", "minimal"),
    ("flood", "minimal"),
    ("flood", USER_FIXTURE),
    ("input_path", "minimal"),
    // the same key path with the engine reached over a detachable
    // session's socket
    ("detach_input", "minimal"),
    ("output_path", "minimal"),
    ("picker", "minimal"),
    ("supervision", "minimal"),
    ("ai_session_active", "minimal"),
    ("ai_streaming", "minimal"),
    ("ai_composer", "minimal"),
    // the composer row against a prompt the byte-per-cell grid is not
    // exact over (see `taps::heavy_composer_seed`): the one shape in the
    // matrix whose per-keystroke fold is bounded by what the composer
    // remembers rather than by arithmetic
    ("ai_composer", "heavy"),
    // the recording's cost under the input path and the scroll moment
    ("dvr_input", "minimal"),
    ("dvr_scroll", "minimal"),
    // two agents in one editor: the list that reaches them, and the key
    // path with both streaming
    ("fleet", "minimal"),
    ("ai_fleet_active", "minimal"),
    // typing in the editor while a video plays in a tile beside it: the
    // key path and the paint path with the tile streaming
    ("live_tile_input", "minimal"),
    ("live_tile_output", "minimal"),
];

/// Cells measured only on the classes named here, and skipped elsewhere.
///
/// A cell is scoped when its bar is armed on some classes and not others:
/// measuring it on a class whose baseline holds no cell for it fails the
/// gate on coverage (a measured row with nothing to compare against),
/// which would turn arming a bar on one class into a red gate on every
/// other. Scoping is the narrow, declared version of that -- the cell is
/// announced as skipped, lands in the same lane a platform block lands in,
/// and the classes it does run on gate it exactly as before.
///
/// The AI rows are scoped to the Linux classes that record them: the
/// controlled one their spec section 3.1 budget rows name (`classes =
/// ["controlled-linux"]`, which is where those budgets are evaluated at
/// all), and the dev class the same host records under shared policy.
/// Widening them further is a recording on the other class's own host,
/// not an edit here alone: a class listed with no cell in its baseline
/// file gates red, which is the point.
///
/// `ai_composer` also runs on `dev-macos`, where the other two cannot: it
/// is the one AI row that starts no turn, so it needs no agent to answer
/// one, and its subject -- what a keystroke costs against a prompt the
/// wrap is not exact over -- is a per-platform number like every other
/// absolute here.
///
/// The two DVR rows run on `controlled-linux` alone, the class their spec
/// section 3.1 budget rows name and the only one that has recorded them.
///
/// The two fleet rows run on `controlled-linux` alone, the class their
/// budget rows name. Their cells there are empty and withdrawn until the
/// seat run records them, so that class gates them as unrecorded. The key
/// path over a detachable session is scoped the same way, for the same
/// reason, and so are the two rows with a video playing in a tile.
pub(crate) const CLASS_SCOPED: &[(&str, &[&str])] = &[
    ("ai_session_active", &["dev-linux", "controlled-linux"]),
    ("ai_streaming", &["dev-linux", "controlled-linux"]),
    (
        "ai_composer",
        &["dev-macos", "dev-linux", "controlled-linux"],
    ),
    ("dvr_input", &["controlled-linux"]),
    ("dvr_scroll", &["controlled-linux"]),
    ("fleet", &["controlled-linux"]),
    ("ai_fleet_active", &["controlled-linux"]),
    ("detach_input", &["controlled-linux"]),
    ("live_tile_input", &["controlled-linux"]),
    ("live_tile_output", &["controlled-linux"]),
];

/// Cells that decompose a gated row instead of being one. They are
/// measured on demand, never selected by `--all`, and refused under
/// `--record`/`--gate`: a bar recorded from one would gate the
/// decomposition rather than the row it exists to explain, and the ones
/// that run an instrumented build take numbers that are not the quantity
/// any recorded bar was taken from.
///
/// `memory/heavy` is the equivalence-matrix resource leg (spec 3.4,
/// ledger E2): it decomposes the gated `memory/minimal` row's own-process
/// number into a three-way reading (bare nvim, view's own process, view's
/// process plus its embedded nvim engine child) under the 15-plugin
/// fixture the gated row does not measure. Diagnostic rather than a new
/// gated cell because arming a new bar across every baseline class is a
/// separate, cross-platform undertaking (see ledger E4 on `picker`); this
/// leg's own value is the recorded evidence its report captures, not a
/// new budget.
pub(crate) const DIAGNOSTIC_MATRIX: &[(&str, &str)] = &[
    ("echo_path", "minimal"),
    ("echo_path", "heavy"),
    ("memory", "heavy"),
];
