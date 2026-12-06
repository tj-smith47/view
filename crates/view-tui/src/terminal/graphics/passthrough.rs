//! Graphics commands handed to tmux to pass on to the terminal behind it.
//!
//! tmux writes a DCS of the form `ESC P tmux ; payload ESC \` to its own
//! terminal unchanged once every `ESC` in the payload is written twice, and
//! only while `allow-passthrough` is `on` or `all`. Captures are in
//! `docs/terminal-probe-wire-capture.md`, "Pictures through tmux".

use std::io::Write;

/// What opens each wrapped command: the DCS introducer, tmux's own name and
/// the doubled `ESC` the command itself opens with.
const OPEN: &[u8] = b"\x1bPtmux;\x1b\x1b";

/// What ends each wrapped command.
const CLOSE: &[u8] = b"\x1b\\";

/// A writer that hands every escape sequence written through it to tmux to
/// pass on, one wrap per command, or writes the bytes as they are when it is
/// off.
///
/// Streams: a command's payload is written in the runs between its `ESC`s,
/// so no second copy of a picture is made. A string command (an APC) ends at
/// its `ESC \`, and a control sequence at its final byte.
pub(super) struct Passthrough<'a, W: Write> {
    out: &'a mut W,
    on: bool,
    state: State,
}

/// Where the writer stands in the command it is wrapping.
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    /// Between commands.
    Outside,
    /// The command's own `ESC` was written and its kind is next.
    Opened,
    /// Inside a string command.
    Text,
    /// Inside a string command, right after an `ESC`.
    TextEscape,
    /// Inside a control sequence.
    Control,
}

impl<'a, W: Write> Passthrough<'a, W> {
    /// A writer onto `out` that wraps when `on`.
    pub(super) fn new(out: &'a mut W, on: bool) -> Self {
        Self {
            out,
            on,
            state: State::Outside,
        }
    }
}

impl<W: Write> Write for Passthrough<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if !self.on {
            self.out.write_all(buf)?;
            return Ok(buf.len());
        }
        let mut at = 0;
        while at < buf.len() {
            let rest = &buf[at..];
            match self.state {
                State::Outside | State::Text => {
                    let run = rest.iter().position(|&b| b == 0x1b).unwrap_or(rest.len());
                    self.out.write_all(&rest[..run])?;
                    at += run;
                    if run < rest.len() {
                        at += 1;
                        if self.state == State::Outside {
                            self.out.write_all(OPEN)?;
                            self.state = State::Opened;
                        } else {
                            self.out.write_all(b"\x1b\x1b")?;
                            self.state = State::TextEscape;
                        }
                    }
                }
                State::Opened => {
                    self.out.write_all(&rest[..1])?;
                    at += 1;
                    self.state = if rest[0] == b'[' {
                        State::Control
                    } else {
                        State::Text
                    };
                }
                State::TextEscape => {
                    self.out.write_all(&rest[..1])?;
                    at += 1;
                    self.state = if rest[0] == b'\\' {
                        self.out.write_all(CLOSE)?;
                        State::Outside
                    } else {
                        State::Text
                    };
                }
                State::Control => {
                    let end = rest.iter().position(|b| (0x40..=0x7e).contains(b));
                    let run = end.map_or(rest.len(), |end| end + 1);
                    self.out.write_all(&rest[..run])?;
                    at += run;
                    if end.is_some() {
                        self.out.write_all(CLOSE)?;
                        self.state = State::Outside;
                    }
                }
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// What `writes` come out as, each handed to the writer on its own.
    fn wrapped(on: bool, writes: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut writer = Passthrough::new(&mut out, on);
        for bytes in writes {
            writer.write_all(bytes).unwrap();
        }
        out
    }

    #[test]
    fn a_command_is_wrapped_once_with_every_escape_doubled() {
        assert_eq!(
            wrapped(true, &[b"\x1b_Ga=d,d=I,i=7,q=2\x1b\\"]),
            b"\x1bPtmux;\x1b\x1b_Ga=d,d=I,i=7,q=2\x1b\x1b\\\x1b\\".to_vec()
        );
    }

    #[test]
    fn each_command_costs_eleven_bytes() {
        let command: &[u8] = b"\x1b_Ga=p,U=1,i=66,p=8196,c=2,r=1,q=2\x1b\\";
        assert_eq!(wrapped(true, &[command]).len(), command.len() + 11);
    }

    #[test]
    fn chunks_are_wrapped_one_by_one_whatever_the_write_boundaries() {
        let whole: &[u8] = b"\x1b_Ga=t,i=1,m=1;QUJD\x1b\\\x1b_Gm=0;REVG\x1b\\";
        let expected = b"\x1bPtmux;\x1b\x1b_Ga=t,i=1,m=1;QUJD\x1b\x1b\\\x1b\\\
                         \x1bPtmux;\x1b\x1b_Gm=0;REVG\x1b\x1b\\\x1b\\"
            .to_vec();
        assert_eq!(wrapped(true, &[whole]), expected);
        // split at every byte, the introducer and the terminator included
        let bytes: Vec<&[u8]> = whole.chunks(1).collect();
        assert_eq!(wrapped(true, &bytes), expected);
        for cut in 1..whole.len() {
            let (a, b) = whole.split_at(cut);
            assert_eq!(wrapped(true, &[a, b]), expected, "cut at {cut}");
        }
    }

    #[test]
    fn a_control_sequence_ends_at_its_final_byte() {
        assert_eq!(
            wrapped(true, &[b"\x1b[?2026h\x1b[?2026l"]),
            b"\x1bPtmux;\x1b\x1b[?2026h\x1b\\\x1bPtmux;\x1b\x1b[?2026l\x1b\\".to_vec()
        );
    }

    #[test]
    fn off_writes_the_bytes_as_they_are() {
        let command: &[u8] = b"\x1b_Ga=d,d=I,i=7,q=2\x1b\\";
        assert_eq!(wrapped(false, &[command]), command.to_vec());
    }
}
