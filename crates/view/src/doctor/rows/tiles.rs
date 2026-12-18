//! The Media and Browser sections: the player and the browser the tiles
//! start, and what each will show on this terminal.

use std::path::Path;

use view_core::config::Source;
use view_native::browser::detect::{Detection, WINDOWS_ABSENT};

use super::super::facts::{Facts, Libmpv, MediaFacts};
use super::super::{Part, Row, Section, Seen, Verdict};
use super::{answered, key, row, tilde};

/// `key`'s value in `facts` and the word for the layer that answered it,
/// or `None` where the facts carry no such key.
fn setting(facts: &Facts, name: &str) -> Option<(String, String, Source)> {
    key(facts, name).map(|k| (k.value.clone(), answered(k), k.source))
}

/// A section titled for `part` holding `rows`.
fn titled(part: Part, rows: Vec<Row>) -> Section {
    Section {
        title: part.title().to_owned(),
        rows,
        note: None,
    }
}

/// What a missing player's row says when media plays nowhere until it is
/// there.
const NOTHING_PLAYS: &str = "audio and video do not play until it is there";

/// The player, libmpv, where media plays, what video shows as and the
/// sound outputs the player tries.
pub(super) fn media(facts: &Facts, media: &MediaFacts) -> Section {
    let home = facts.home.as_deref();
    if let Some((_, source, _)) = setting(facts, "media.enabled").filter(|(v, ..)| v == "false") {
        return titled(
            Part::Media,
            vec![row(Verdict::Ok, "media", "off: audio and video open as text").from(source)],
        );
    }
    let (player, player_from, _) = setting(facts, "media.player").unwrap_or((
        "mpv".to_owned(),
        String::new(),
        Source::Derived,
    ));
    let mut rows = vec![match &media.player {
        Some(path) => row(Verdict::Ok, "player", tilde(path, home)).from(player_from),
        None => missing_player(&player, media.in_tile).from(player_from),
    }];
    rows.push(match &media.libmpv {
        Libmpv::Opened { major, minor } => {
            row(Verdict::Ok, "libmpv", format!("client API {major}.{minor}"))
        }
        Libmpv::Absent => row(Verdict::Note, "libmpv", "not found").hinted(
            "videos play full screen; install libmpv to play them in a tile beside your files",
        ),
        Libmpv::Unopenable(why) => row(Verdict::Warn, "libmpv", "could not be opened")
            .hinted(format!("{why}, so videos play full screen")),
    });
    let (mode, mode_from, _) =
        setting(facts, "media.mode").unwrap_or(("auto".to_owned(), String::new(), Source::Derived));
    let place = if media.in_tile {
        row(Verdict::Ok, "plays in", "a tile")
    } else if mode == "pane" {
        row(Verdict::Note, "plays in", "the whole screen")
            .hinted("install libmpv to play in a tile, or write [media] mode = \"auto\"")
    } else {
        row(Verdict::Ok, "plays in", "the whole screen")
    };
    rows.push(place.from(mode_from).seen(Seen::Predicted));
    rows.push(row(Verdict::Ok, "video", video(facts, media, &player)).seen(Seen::Predicted));
    rows.push(sound_row(facts, media));
    titled(Part::Media, rows)
}

/// The row for `player`, `[media] player`, when a start would find no
/// such program, and media does or does not play `in_tile` without it.
fn missing_player(player: &str, in_tile: bool) -> Row {
    let named = Path::new(player);
    let path = view_core::native::open::names_a_path(named);
    let value = format!("{player} not found");
    let hint = match (in_tile, path) {
        (true, false) => format!(
            "media plays in a tile through libmpv; install {player} for the full-screen player \
             view falls back to"
        ),
        (true, true) => "media plays in a tile through libmpv; correct the path of the \
                         full-screen player view falls back to"
            .to_owned(),
        (false, true) => NOTHING_PLAYS.to_owned(),
        (false, false) if player == "mpv" => {
            format!("{NOTHING_PLAYS}: install mpv, or name another player in [media] player")
        }
        (false, false) => format!("{NOTHING_PLAYS}: install {player}, or correct [media] player"),
    };
    let verdict = if in_tile {
        Verdict::Note
    } else {
        Verdict::Warn
    };
    row(verdict, "player", value).hinted(hint)
}

/// What video shows as: drawn by the tile, or by `player` told the video
/// output [`crate::media::video_output`] chooses. Of a player that is not
/// mpv, only the output it is told is known.
fn video(facts: &Facts, media: &MediaFacts, player: &str) -> String {
    let caps = facts.terminal.caps;
    if media.in_tile {
        let shown = if view_tui::paint::draws_pixels(caps) {
            "pixels"
        } else {
            "half blocks"
        };
        return shown.to_owned();
    }
    let output = crate::media::video_output(caps.kitty_graphics);
    let mpv = Path::new(player)
        .file_stem()
        .is_some_and(|stem| stem == "mpv");
    match (mpv, output) {
        (true, "kitty") => "pixels".to_owned(),
        (true, _) => "text cells".to_owned(),
        (false, _) => format!("{player} is started with --vo={output}"),
    }
}

/// The sound outputs the player is told to try, and where that came from.
fn sound_row(facts: &Facts, media: &MediaFacts) -> Row {
    let (_, from, _) = setting(facts, "media.audio_output").unwrap_or((
        String::new(),
        "default".to_owned(),
        Source::Derived,
    ));
    match &media.sound {
        None => row(Verdict::Ok, "sound", "the player's own order").from(from),
        Some(outputs) if media.sound_named => row(Verdict::Ok, "sound", outputs.clone()).from(from),
        Some(outputs) => row(Verdict::Note, "sound", outputs.clone())
            .from(from)
            .hinted(
                "no PipeWire server is running, so the player tries these outputs in order; if \
                 you hear nothing, name yours in view.toml:",
            )
            .run("[media] audio_output = \"pulse\""),
    }
}

/// What a browser row says to a person who does not use the tile.
const BROWSER_OFF: &str = "if you do not use the browser tile, write [browser] enabled = false in \
     view.toml";

/// The browser the tile would drive, what its page shows as and the
/// profile it keeps.
pub(super) fn browser(facts: &Facts, detection: &Detection) -> Section {
    let home = facts.home.as_deref();
    if let Some((_, source, _)) = setting(facts, "browser.enabled").filter(|(v, ..)| v == "false") {
        return titled(
            Part::Browser,
            vec![row(Verdict::Ok, "browser", "off").from(source)],
        );
    }
    let from = setting(facts, "browser.binary").map_or_else(String::new, |(_, from, _)| from);
    let mut rows = vec![match detection {
        Detection::Found {
            path,
            confinement: None,
        } => row(Verdict::Ok, "browser", tilde(path, home)).from(from),
        Detection::Found {
            path,
            confinement: Some(kind),
        } => row(
            Verdict::Note,
            "browser",
            format!("{} is a {} package", tilde(path, home), kind.word()),
        )
        .from(from)
        .hinted(format!(
            "its confinement may keep it from talking to view; if the browser tile stays \
             blank, set [browser] binary to a Chromium installed outside {}",
            kind.word()
        )),
        Detection::Refused(_) => row(Verdict::Warn, "browser", "will not be started")
            .from(from)
            .hinted(format!(
                "as root, Chromium will not run sandboxed and view keeps its sandbox on; run \
                 view as a normal user, or {BROWSER_OFF}"
            )),
        // nothing is searched for on Windows, so there is no browser to name
        Detection::Absent {
            reason: Some(reason),
            ..
        } if reason == WINDOWS_ABSENT => row(Verdict::Warn, "browser", "not available on Windows")
            .from(from)
            .hinted(BROWSER_OFF),
        absent => {
            let found = match absent {
                Detection::Absent {
                    searched,
                    reason: None,
                } => format!(
                    "no Chromium-family browser was found (searched {})",
                    searched.join(", ")
                ),
                _ => "[browser] binary names no program view can run".to_owned(),
            };
            row(Verdict::Warn, "browser", "not found")
                .from(from)
                .hinted(format!(
                    "{found}; {BROWSER_OFF}, and to name the browser view starts:"
                ))
                .run("[browser] binary = \"/usr/bin/chromium\"")
        }
    }];
    if matches!(detection, Detection::Found { .. }) {
        let shows = if view_tui::paint::draws_pixels(facts.terminal.caps) {
            "pixels"
        } else {
            "half blocks"
        };
        rows.push(row(Verdict::Ok, "page", shows).seen(Seen::Predicted));
    }
    if let Some((value, from, _)) = setting(facts, "browser.profile") {
        rows.push(row(Verdict::Ok, "profile", value).from(from));
    }
    titled(Part::Browser, rows)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::path::PathBuf;

    use view_core::config::Source;
    use view_native::browser::detect::{Detection, ROOT_NOTICE, WINDOWS_ABSENT};

    use super::super::super::facts::{Facts, Libmpv, MediaFacts};
    use super::super::super::{Row, Seen, Verdict};
    use super::super::tests::{labelled, sample, section};
    use super::super::{report, Part};

    fn media_rows(edit: impl FnOnce(&mut Facts)) -> Vec<Row> {
        let mut facts = sample();
        edit(&mut facts);
        section(&report(&facts, Some(Part::Media)), "Media").to_vec()
    }

    fn set(facts: &mut Facts, name: &str, value: &str, source: Source) {
        let at = facts
            .config
            .keys
            .iter()
            .position(|row| row.name == name)
            .unwrap();
        facts.config.keys[at].value = value.to_owned();
        facts.config.keys[at].source = source;
    }

    fn media_facts(facts: &mut Facts) -> &mut MediaFacts {
        facts.media.as_mut().unwrap()
    }

    fn not_in_a_tile(facts: &mut Facts) {
        let media = media_facts(facts);
        media.libmpv = Libmpv::Absent;
        media.in_tile = false;
    }

    #[test]
    fn a_missing_player_while_media_plays_in_a_tile_is_a_note() {
        let rows = media_rows(|facts| media_facts(facts).player = None);
        let player = labelled(&rows, "player");
        assert_eq!(player.verdict, Some(Verdict::Note));
        assert_eq!(player.value, "mpv not found");
        assert_eq!(
            player.hint.as_deref(),
            Some(
                "media plays in a tile through libmpv; install mpv for the full-screen player \
                 view falls back to"
            )
        );
        assert_eq!(labelled(&rows, "plays in").value, "a tile");
        let named = media_rows(|facts| {
            media_facts(facts).player = None;
            set(facts, "media.player", "/opt/x/mpv", Source::File);
        });
        let player = labelled(&named, "player");
        assert_eq!(player.verdict, Some(Verdict::Note));
        assert_eq!(player.value, "/opt/x/mpv not found");
        assert_eq!(player.source.as_deref(), Some("config file"));
    }

    #[test]
    fn a_missing_player_with_no_tile_is_a_warning_that_nothing_plays() {
        let rows = media_rows(|facts| {
            not_in_a_tile(facts);
            media_facts(facts).player = None;
        });
        let player = labelled(&rows, "player");
        assert_eq!(player.verdict, Some(Verdict::Warn));
        assert_eq!(player.value, "mpv not found");
        assert_eq!(
            player.hint.as_deref(),
            Some(
                "audio and video do not play until it is there: install mpv, or name another \
                 player in [media] player"
            )
        );
        let named = media_rows(|facts| {
            not_in_a_tile(facts);
            media_facts(facts).player = None;
            set(facts, "media.player", "vlc", Source::File);
        });
        let player = labelled(&named, "player");
        assert_eq!(player.verdict, Some(Verdict::Warn));
        assert_eq!(player.value, "vlc not found");
        assert!(
            player
                .hint
                .as_deref()
                .unwrap()
                .ends_with("install vlc, or correct [media] player"),
            "{player:?}"
        );
        let path = media_rows(|facts| {
            not_in_a_tile(facts);
            media_facts(facts).player = None;
            set(facts, "media.player", "/opt/x/mpv", Source::File);
        });
        let player = labelled(&path, "player");
        assert_eq!(player.value, "/opt/x/mpv not found");
        assert_eq!(
            player.hint.as_deref(),
            Some("audio and video do not play until it is there")
        );
    }

    #[test]
    fn absent_or_unopenable_libmpv_means_the_whole_screen_on_every_row() {
        for libmpv in [
            Libmpv::Absent,
            Libmpv::Unopenable("libmpv.so.2: bad ELF".to_owned()),
        ] {
            let rows = media_rows(|facts| {
                let media = media_facts(facts);
                media.libmpv = libmpv.clone();
                media.in_tile = false;
                media.player = None;
            });
            let place = labelled(&rows, "plays in");
            assert_eq!(place.value, "the whole screen", "{libmpv:?}");
            assert_eq!(place.verdict, Some(Verdict::Ok));
            assert_eq!(place.seen, Seen::Predicted);
            assert_eq!(labelled(&rows, "video").value, "text cells", "{libmpv:?}");
            let player = labelled(&rows, "player");
            assert_eq!(player.verdict, Some(Verdict::Warn), "{libmpv:?}");
            assert!(
                player
                    .hint
                    .as_deref()
                    .unwrap()
                    .starts_with("audio and video do not play"),
                "{player:?}"
            );
            let row = labelled(&rows, "libmpv");
            assert_ne!(row.verdict, Some(Verdict::Ok), "{libmpv:?}");
            assert!(
                row.hint.as_deref().unwrap().contains("full screen"),
                "{row:?}"
            );
        }
        let unopenable = media_rows(|facts| {
            media_facts(facts).libmpv = Libmpv::Unopenable("libmpv.so.2: bad ELF".to_owned());
        });
        assert!(
            labelled(&unopenable, "libmpv")
                .hint
                .as_deref()
                .unwrap()
                .starts_with("libmpv.so.2: bad ELF, so"),
            "{unopenable:?}"
        );
    }

    #[test]
    fn pane_mode_without_libmpv_says_how_to_play_in_a_tile() {
        let rows = media_rows(|facts| {
            not_in_a_tile(facts);
            set(facts, "media.mode", "pane", Source::File);
        });
        let place = labelled(&rows, "plays in");
        assert_eq!(place.verdict, Some(Verdict::Note));
        assert_eq!(
            place.hint.as_deref(),
            Some("install libmpv to play in a tile, or write [media] mode = \"auto\"")
        );
    }

    #[test]
    fn the_video_row_is_what_the_tile_or_the_player_draws_with() {
        let tile = media_rows(|_| {});
        assert_eq!(labelled(&tile, "video").value, "half blocks");
        let pixels = media_rows(|facts| {
            facts.terminal.caps = facts.terminal.caps.with_kitty_graphics(true);
        });
        assert_eq!(labelled(&pixels, "video").value, "pixels");
        let full_screen = media_rows(|facts| {
            not_in_a_tile(facts);
            facts.terminal.caps = facts.terminal.caps.with_kitty_graphics(true);
        });
        assert_eq!(labelled(&full_screen, "video").value, "pixels");
        let other = media_rows(|facts| {
            not_in_a_tile(facts);
            set(facts, "media.player", "vlc", Source::File);
        });
        assert_eq!(
            labelled(&other, "video").value,
            "vlc is started with --vo=tct"
        );
    }

    #[test]
    fn the_sound_row_is_a_note_only_when_view_chose_the_outputs() {
        let chosen = media_rows(|_| {});
        let sound = labelled(&chosen, "sound");
        assert_eq!(sound.verdict, Some(Verdict::Note));
        assert_eq!(sound.source.as_deref(), Some("default"));
        assert_eq!(
            sound.hint.as_deref(),
            Some(
                "no PipeWire server is running, so the player tries these outputs in order; if \
                 you hear nothing, name yours in view.toml:"
            )
        );
        assert_eq!(
            sound.command.as_deref(),
            Some("[media] audio_output = \"pulse\"")
        );
        // `auto` written in the file is the same choice as no line at all
        let auto_in_file = media_rows(|facts| {
            set(facts, "media.audio_output", "auto", Source::File);
        });
        assert_eq!(
            labelled(&auto_in_file, "sound").verdict,
            Some(Verdict::Note)
        );
        let own = media_rows(|facts| media_facts(facts).sound = None);
        let sound = labelled(&own, "sound");
        assert_eq!(
            (sound.value.as_str(), sound.verdict, sound.hint.as_deref()),
            ("the player's own order", Some(Verdict::Ok), None)
        );
        let named = media_rows(|facts| {
            let media = media_facts(facts);
            media.sound = Some("alsa".to_owned());
            media.sound_named = true;
            set(facts, "media.audio_output", "alsa", Source::Env);
        });
        let sound = labelled(&named, "sound");
        assert_eq!(
            (sound.value.as_str(), sound.source.as_deref(), sound.verdict),
            ("alsa", Some("VIEW_MEDIA_AUDIO_OUTPUT"), Some(Verdict::Ok))
        );
        assert_eq!(sound.hint, None);
    }

    #[test]
    fn media_turned_off_is_one_row() {
        let rows = media_rows(|facts| set(facts, "media.enabled", "false", Source::File));
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert_eq!(rows[0].value, "off: audio and video open as text");
    }

    fn browser_rows(detection: Detection) -> Vec<Row> {
        let mut facts = sample();
        facts.browser = Some(detection);
        section(&report(&facts, Some(Part::Browser)), "Browser").to_vec()
    }

    #[test]
    fn the_browser_row_is_the_tiles_own_notice_and_the_lines_to_paste() {
        let refused = browser_rows(Detection::Refused(ROOT_NOTICE));
        let row = labelled(&refused, "browser");
        assert_eq!(row.verdict, Some(Verdict::Warn));
        let hint = row.hint.as_deref().unwrap();
        assert!(
            hint.starts_with("as root, Chromium will not run sandboxed"),
            "{hint}"
        );
        assert!(
            hint.contains("if you do not use the browser tile, write [browser] enabled = false"),
            "{hint}"
        );
        assert_eq!(row.command, None);
        assert!(refused.iter().all(|row| row.label != "page"));
        let absent = Detection::Absent {
            searched: vec!["chromium".to_owned(), "google-chrome".to_owned()],
            reason: None,
        };
        let rows = browser_rows(absent.clone());
        let row = labelled(&rows, "browser");
        assert_eq!(row.verdict, Some(Verdict::Warn));
        let hint = row.hint.as_deref().unwrap();
        assert!(
            hint.starts_with(
                "no Chromium-family browser was found (searched chromium, google-chrome);"
            ),
            "{hint}"
        );
        assert!(hint.contains("[browser] enabled = false"), "{hint}");
        assert!(hint.ends_with(':'), "{hint}");
        assert_eq!(
            row.command.as_deref(),
            Some("[browser] binary = \"/usr/bin/chromium\"")
        );
        let windows = browser_rows(Detection::Absent {
            searched: Vec::new(),
            reason: Some(WINDOWS_ABSENT.to_owned()),
        });
        let row = labelled(&windows, "browser");
        assert_eq!(
            (row.value.as_str(), row.verdict, row.command.as_deref()),
            ("not available on Windows", Some(Verdict::Warn), None)
        );
        let hint = row.hint.as_deref().unwrap();
        assert!(hint.contains("[browser] enabled = false"), "{hint}");
        let found = browser_rows(Detection::Found {
            path: PathBuf::from("/usr/bin/chromium"),
            confinement: None,
        });
        let row = labelled(&found, "browser");
        assert_eq!(
            (row.value.as_str(), row.verdict, row.hint.as_deref()),
            ("/usr/bin/chromium", Some(Verdict::Ok), None)
        );
        assert_eq!(row.source.as_deref(), Some("default"));
        assert_eq!(labelled(&found, "page").value, "half blocks");
        assert_eq!(labelled(&found, "profile").value, "ephemeral");
    }
}
