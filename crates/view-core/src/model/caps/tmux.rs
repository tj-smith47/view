//! The one rule for whether pictures sent through tmux draw: what the
//! terminal behind tmux answered, and what tmux says about every terminal
//! attached to its server.

/// What tmux says about one terminal attached to view's tmux server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TmuxClient {
    /// What the name the terminal gave tmux says.
    pub name: ClientName,
    /// Whether tmux writes a 24-bit foreground colour to the terminal as it
    /// is, which names the picture a placeholder cell shows.
    pub foreground: bool,
    /// Whether tmux writes the underline colour to the terminal, which
    /// names the placement a placeholder cell shows.
    pub underline: bool,
}

/// What the name a terminal gave tmux says about placeholder cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientName {
    /// A name of a terminal that draws placeholder cells in place.
    Draws,
    /// A name of a terminal that draws none.
    Refused,
    /// tmux holds no name for the terminal.
    Unnamed,
}

/// Whether pictures sent through tmux draw, and when they do not, the first
/// reason. The reasons are ordered: a terminal that draws no placeholder
/// cells outranks one tmux holds no name for, and both outrank the colours
/// tmux drops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TmuxPictures {
    /// The graphics query sent through tmux was not answered `OK`.
    Unanswered,
    /// No read of tmux's clients has come back, or it found none.
    NoClient,
    /// A terminal is named as one that draws no placeholder cells.
    Refused,
    /// tmux holds no name for a terminal.
    Unnamed,
    /// tmux writes a terminal a 256-colour foreground, so every placeholder
    /// cell names the wrong picture.
    NoForeground,
    /// tmux drops the underline colour for a terminal, so two placements
    /// of one picture draw wrong.
    NoUnderline,
    /// Every terminal draws the pictures.
    Drawn,
}

impl TmuxClient {
    /// Whether this terminal fails the check for `reason`.
    #[must_use]
    pub fn fails(self, reason: TmuxPictures) -> bool {
        match reason {
            TmuxPictures::Refused => self.name == ClientName::Refused,
            TmuxPictures::Unnamed => self.name == ClientName::Unnamed,
            TmuxPictures::NoForeground => !self.foreground,
            TmuxPictures::NoUnderline => !self.underline,
            TmuxPictures::Unanswered | TmuxPictures::NoClient | TmuxPictures::Drawn => false,
        }
    }
}

/// Every terminal tmux listed in one read, folded to what the rule reads:
/// how many there were, the first reason by name and the first reason by
/// colour any of them fails, and whether tmux passes on what a hidden pane
/// sends.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TmuxClients {
    count: usize,
    by_name: Option<TmuxPictures>,
    by_colour: Option<TmuxPictures>,
    /// Whether `allow-passthrough` is `all`, under which tmux passes on a
    /// picture sent while view's window is hidden.
    pub passes_hidden: bool,
}

impl TmuxClients {
    /// The terminals `clients`, read with `allow-passthrough` at `all` when
    /// `passes_hidden`.
    #[must_use]
    pub fn read(clients: impl IntoIterator<Item = TmuxClient>, passes_hidden: bool) -> Self {
        let mut folded = Self {
            passes_hidden,
            ..Self::default()
        };
        for client in clients {
            folded.count += 1;
            let first = |reasons: &[TmuxPictures]| {
                reasons.iter().copied().find(|reason| client.fails(*reason))
            };
            let name = first(&[TmuxPictures::Refused, TmuxPictures::Unnamed]);
            let colour = first(&[TmuxPictures::NoForeground, TmuxPictures::NoUnderline]);
            folded.by_name = folded.by_name.into_iter().chain(name).min();
            folded.by_colour = folded.by_colour.into_iter().chain(colour).min();
        }
        folded
    }

    /// Whether some terminal in the read had no name tmux knows.
    #[must_use]
    pub fn unnamed(&self) -> bool {
        self.by_name == Some(TmuxPictures::Unnamed)
    }

    /// How many terminals the read listed.
    #[must_use]
    pub fn count(&self) -> usize {
        self.count
    }
}

/// Whether pictures sent through tmux draw: the graphics query sent through
/// tmux was answered `OK`, and every terminal on tmux's server passes, by
/// its name and by the two colours a placeholder cell carries.
///
/// The terminal's own `U=1` answer to the placeholder feature query
/// (`placeholders`) stands in for the name check only, and only with
/// exactly one terminal attached, since an answer cannot be told apart
/// among several. A read that has not come back (`None`) is no client.
#[must_use]
pub fn tmux_pictures(
    answered: bool,
    placeholders: bool,
    clients: Option<TmuxClients>,
) -> TmuxPictures {
    if !answered {
        return TmuxPictures::Unanswered;
    }
    let Some(clients) = clients.filter(|clients| clients.count > 0) else {
        return TmuxPictures::NoClient;
    };
    let named = placeholders && clients.count == 1;
    let by_name = clients.by_name.filter(|_| !named);
    by_name.or(clients.by_colour).unwrap_or(TmuxPictures::Drawn)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KITTY: TmuxClient = TmuxClient {
        name: ClientName::Draws,
        foreground: true,
        underline: true,
    };
    const WEZTERM: TmuxClient = TmuxClient {
        name: ClientName::Refused,
        ..KITTY
    };

    fn verdict(placeholders: bool, clients: &[TmuxClient]) -> TmuxPictures {
        tmux_pictures(
            true,
            placeholders,
            Some(TmuxClients::read(clients.iter().copied(), false)),
        )
    }

    #[test]
    fn pictures_draw_only_when_answered_and_every_client_passes() {
        assert_eq!(verdict(false, &[KITTY, KITTY]), TmuxPictures::Drawn);
        assert_eq!(
            tmux_pictures(false, true, Some(TmuxClients::read([KITTY], false))),
            TmuxPictures::Unanswered
        );
        assert_eq!(tmux_pictures(true, true, None), TmuxPictures::NoClient);
        assert_eq!(verdict(true, &[]), TmuxPictures::NoClient);
        assert_eq!(verdict(false, &[KITTY, WEZTERM]), TmuxPictures::Refused);
        let unnamed = TmuxClient {
            name: ClientName::Unnamed,
            ..KITTY
        };
        assert_eq!(verdict(false, &[unnamed, WEZTERM]), TmuxPictures::Refused);
        assert_eq!(verdict(false, &[unnamed]), TmuxPictures::Unnamed);
        let no_fg = TmuxClient {
            foreground: false,
            ..KITTY
        };
        let no_ul = TmuxClient {
            underline: false,
            ..KITTY
        };
        assert_eq!(verdict(false, &[no_ul, no_fg]), TmuxPictures::NoForeground);
        assert_eq!(verdict(false, &[KITTY, no_ul]), TmuxPictures::NoUnderline);
    }

    #[test]
    fn the_feature_answer_stands_in_for_one_clients_name_and_nothing_else() {
        let unnamed = TmuxClient {
            name: ClientName::Unnamed,
            ..KITTY
        };
        assert_eq!(verdict(true, &[WEZTERM]), TmuxPictures::Drawn);
        assert_eq!(verdict(true, &[unnamed]), TmuxPictures::Drawn);
        // with a second terminal the answer cannot be told apart
        assert_eq!(verdict(true, &[KITTY, WEZTERM]), TmuxPictures::Refused);
        assert_eq!(verdict(true, &[unnamed, unnamed]), TmuxPictures::Unnamed);
        // never for the colours
        let no_fg = TmuxClient {
            foreground: false,
            ..WEZTERM
        };
        assert_eq!(verdict(true, &[no_fg]), TmuxPictures::NoForeground);
        let no_ul = TmuxClient {
            underline: false,
            ..KITTY
        };
        assert_eq!(verdict(true, &[no_ul]), TmuxPictures::NoUnderline);
    }

    #[test]
    fn a_client_fails_only_the_checks_it_misses() {
        let both = TmuxClient {
            name: ClientName::Refused,
            foreground: false,
            underline: true,
        };
        assert!(both.fails(TmuxPictures::Refused) && both.fails(TmuxPictures::NoForeground));
        assert!(!both.fails(TmuxPictures::Unnamed) && !both.fails(TmuxPictures::NoUnderline));
        assert!(TmuxClients::read(
            [
                KITTY,
                TmuxClient {
                    name: ClientName::Unnamed,
                    ..KITTY
                }
            ],
            true
        )
        .unnamed());
        assert!(TmuxClients::read([KITTY], true).passes_hidden);
    }
}
