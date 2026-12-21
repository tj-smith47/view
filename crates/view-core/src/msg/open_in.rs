//! Where a picker result opens, and where a window moves to a tab page.

/// The window a picker result opens in.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenIn {
    /// The window the picker was opened from.
    Current,
    /// A vertical split of it.
    Vertical,
    /// A horizontal split of it.
    Horizontal,
    /// A new tab.
    Tab,
}

/// Where [`MoveWindowToTabpage`](super::RpcCall::MoveWindowToTabpage)
/// takes a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabpageDestination {
    /// Tabpage N, one-based in `tabpagenr('$')`'s own numbering. Past the
    /// last tabpage a new one opens at the end.
    Tabpage(u32),
    /// A new tabpage after the current one, where `<C-w>T` opens it.
    NewAfterCurrent,
    /// A new tabpage before tabpage N, where `<C-w>{N}T` opens it.
    NewBefore(u32),
}
