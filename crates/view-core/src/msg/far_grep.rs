//! What a search on the far host reports when it could not search.

/// Why a search on the far host has no matches to show: no program there
/// could start, the one that ran ended in error, or the root names nothing
/// on that host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FarGrepFailure {
    /// None of the programs tried could start a search of the root, named
    /// in the order they were tried.
    NoProgram(Vec<String>),
    /// The program that ran ended in error having matched nothing.
    Failed {
        /// The program's name.
        program: String,
        /// Its exit code.
        code: i64,
        /// The first bytes it wrote to its error output.
        stderr: String,
    },
    /// The root the search was asked to search does not exist on the far
    /// host.
    Missing,
}
