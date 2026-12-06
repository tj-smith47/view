//! Which side of the current window a windowed surface splits off.

/// Which side of the current window a windowed surface splits off.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinSplit {
    /// To the left of the current window.
    Left,
    /// To the right of it.
    Right,
    /// Above it.
    Above,
    /// Below it.
    Below,
}

impl WinSplit {
    /// The word `nvim_open_win`'s own `split` field takes.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Above => "above",
            Self::Below => "below",
        }
    }

    /// Whether the split divides the screen sideways, which is the axis a
    /// surface anchored to a side owns.
    #[must_use]
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    /// The split that puts a surface at `anchor`.
    ///
    /// `view-native`'s `config::surfaces::anchors` restricts a windowed
    /// surface to `Left`/`Right`/`Top`/`Bottom` under
    /// `SurfacePlacement::Windowed`, so the five arms below for `Center` and
    /// the corners are never reached by a windowed open. Each still names
    /// its own split (`Left`, matching the sidebar `Left` already gets)
    /// because a wildcard arm stops the compiler from catching a real anchor
    /// `Anchor` gains later.
    #[must_use]
    pub const fn for_anchor(anchor: crate::native::geometry::Anchor) -> Self {
        match anchor {
            crate::native::geometry::Anchor::Right => Self::Right,
            crate::native::geometry::Anchor::Top => Self::Above,
            crate::native::geometry::Anchor::Bottom => Self::Below,
            crate::native::geometry::Anchor::Left
            | crate::native::geometry::Anchor::Center
            | crate::native::geometry::Anchor::TopLeft
            | crate::native::geometry::Anchor::TopRight
            | crate::native::geometry::Anchor::BottomLeft
            | crate::native::geometry::Anchor::BottomRight => Self::Left,
        }
    }
}
