//! How one spawn attempt failed, as [`Engine::spawn`](super::Engine::spawn)
//! decides whether to try again.

use crate::handle::EngineError;

/// Why one spawn attempt failed, split by whether repeating it can change
/// the answer.
///
/// The distinction exists for one condition only: an editor started in the
/// moment an installer is still writing the binary. Linux refuses that exec
/// outright and [`spawn_past_busy_text`](super::spawn_past_busy_text) retries
/// the refusal; macOS lets the exec through and the kernel kills the image
/// instead, so the same race arrives here, as a handshake nothing can answer.
pub(super) enum SpawnAttempt {
    /// A failure a second attempt cannot get past: a missing binary, a
    /// refused config, a child that started and then failed the handshake
    /// on its own terms.
    Fatal(EngineError),
    /// The child was killed by the kernel before it could answer, inside
    /// the window an exec-time kill lands in (see
    /// [`killed_at_spawn`](super::killed_at_spawn)).
    KilledAtSpawn(EngineError),
    /// The child exited because it could not bind the socket view handed
    /// it: an `nvim_bin` that runs the editor as another user, or in a
    /// sandbox that cannot reach view's directory, on this host or the far
    /// side.
    ListenRefused(EngineError),
}

impl SpawnAttempt {
    /// The error to report once no attempt is left: both variants carry the
    /// failure the caller would have seen without any retry at all.
    pub(super) fn into_error(self) -> EngineError {
        match self {
            Self::Fatal(err) | Self::KilledAtSpawn(err) | Self::ListenRefused(err) => err,
        }
    }
}

impl From<EngineError> for SpawnAttempt {
    fn from(err: EngineError) -> Self {
        Self::Fatal(err)
    }
}

impl From<std::io::Error> for SpawnAttempt {
    fn from(err: std::io::Error) -> Self {
        Self::Fatal(EngineError::Io(err))
    }
}
