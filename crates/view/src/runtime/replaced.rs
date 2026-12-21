//! Answers stamped by an engine this session has already replaced.

use view_core::msg::Msg;

/// Whether `msg` answers a request an engine other than the `running` one
/// was sent, logging the drop when it does.
///
/// A grid refusal from a replaced connection names a grid the replacement
/// numbers afresh, and read against the replacement's grids it would ask
/// again for a window that never refused.
pub(super) fn dropped(msg: &Msg, running: u64) -> bool {
    let Msg::GridRequestRefused { generation, .. } = *msg else {
        return false;
    };
    if generation == running {
        return false;
    }
    crate::vlog::log_with("layout", || {
        format!(
            "dropped a grid refusal from replaced engine generation {generation} \
             (running {running})"
        )
    });
    true
}
