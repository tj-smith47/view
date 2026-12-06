# Wire capture: the terminal capability probe's queries and replies

Captured live against real emulators: every value below reflects an actual run
against a real terminal. Source of truth for every escape sequence
`crates/view-tui/src/tiers.rs` writes at startup and for every reply shape
`scan_replies` decodes, so no wire string in the detection path rests on
recall.

The wire strings this doc traces:

| Constant | Bytes | Traced by |
|---|---|---|
| `QUERY_SYNC` | `\x1b[?2026$p` | every capture below |
| `QUERY_KITTY` | `\x1b[?u` | every capture below |
| `QUERY_TRUECOLOR` | `\x1b[48;2;1;2;3m\x1bP$qm\x1b\\\x1b[0m` | every capture below |
| `QUERY_DA1_FENCE` | `\x1b[c` | every capture below |
| `QUERY_BOX_GLYPH` | `\r` `╭` `\x1b[6n` `\r\x1b[K` | every capture below |
| `QUERY_KITTY_GRAPHICS` | `\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\` | J to AB |
| `QUERY_XTVERSION` | `\x1b[>0q` | P to AB |
| `QUERY_TMUX_GRAPHICS` | `\x1bPtmux;\x1b\x1b_Gi=34,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\x1b\\\x1b\\` | AC |
| `QUERY_TMUX_PLACEHOLDERS` | `\x1bPtmux;\x1b\x1b_Ga=q,i=33,e=T,U=1\x1b\x1b\\\x1b\\` | AC |

Captures A to I recorded the box-glyph probe before any code sent it, and
`QUERY_BOX_GLYPH` is that question as `Probe::start` writes it. Captures J to O
recorded the batch with `QUERY_KITTY_GRAPHICS` in it. Captures A to O predate
the XTVERSION query. Captures P to AB recorded the batch with `QUERY_XTVERSION`
in it, as `Probe::start` writes it.
`writes_the_query_batch_before_reading_any_reply` asserts the whole batch
against the `sent:` line below, byte for byte, so a query that drifts from these
captures fails. `every_live_capture_resolves_to_what_the_doc_reads_it_as` reads
each capture's `received:` line out of this page and checks it against its
`hex:` dump, so a capture edited here is the capture the test decodes.

## Capture method

`scripts/capture-terminal-probe.sh` writes the batch and dumps what came back,
hex and escaped, beside the terminal's identity. It takes the terminal into raw
mode *before* the queries go out (canonical mode holds a reply that carries no
newline, which is every reply here) and bounds the read with `VMIN=0`/`VTIME`,
so a terminal that answers nothing ends the window on the timer and stops
there; it never blocks indefinitely. It sources nothing and builds nothing,
because it is copied to hosts that have no clone of this repo.

```
$ sh scripts/capture-terminal-probe.sh probe ~/probe-out.txt
$ sh scripts/capture-terminal-probe.sh keys  ~/probe-key.txt
```

The batch is written in one `write`, in `Probe::start`'s order, with the
version query, the graphics query and the box-glyph probe ahead of the DA1
fence:

```
sent:     \x1b[?2026$p\x1b[?u\x1b[48;2;1;2;3m\x1bP$qm\x1b\\\x1b[0m\x1b[>0q\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\r\xe2\x95\xad\x1b[6n\r\x1b[K\x1b[c
```

Captures A to I were taken before the graphics query joined the batch, and
their `sent:` line is the batch without it. Captures J to O were taken with the
graphics query and without the version query. Captures P to AB were taken with
the batch above.

The emulators were reached headlessly:

| Emulator | How it was driven |
|---|---|
| kitty 0.45.0 | `xvfb-run -a kitty --config NONE -o close_on_child_death=yes -- sh -c '<harness>'` |
| tmux 3.6 | the same kitty, running `tmux -f /dev/null new-session '<harness>'` |
| GNU screen 4.09.01 | the same kitty, running `screen -c <rc> sh -c '<harness>'` |
| mbp shell | the same kitty, running `ssh -tt mbp "zsh -lc 'sh ~/viewcap.sh …'"` |
| Windows ConPTY | `ssh -tt winserver 'powershell -NoProfile -File probe.ps1'` |
| kitty 0.26.5 on the mbp | `/Applications/kitty.app/Contents/MacOS/kitty --config NONE -- sh '<harness>'`, from an ssh login on the mbp |
| WezTerm on the mbp | `wezterm -n start --always-new-process -- sh '<harness>'`, from an ssh login on the mbp |
| Windows ConPTY under kitty | the dev-linux kitty, running `ssh -tt winserver 'powershell -NoProfile -File probe.ps1'` |
| Windows ssh client | `ssh -tt winserver "ssh.exe -tt dev-linux 'sh capture-terminal-probe.sh probe <out>'; exit"`, stdin held open, no terminal on the dev-linux side |
| Windows ssh client under kitty | the dev-linux kitty, running the same command |
| mosh | kitty 0.26.5 on the mbp, running `mosh --server="LANG=C.UTF-8 mosh-server" apps -- sh '<harness>'`, from an ssh login on the mbp |

Keypresses were produced by the emulator's own key encoder: none were typed by
hand, none spelled out: `kitten @ send-key shift+f3` for kitty,
`tmux send-keys S-F3` for tmux. What the harness read is what the emulator
would have sent a real finger.

Windows has no `sh`; its capture used the equivalent PowerShell, reproduced
verbatim in the Windows section below.

## Host and terminal matrix

| # | Host | Terminal | `TERM` | `COLORTERM` |
|---|---|---|---|---|
| A | dev-linux (`apps`, Linux 7.0.0-30) | kitty 0.45.0 | `xterm-kitty` | `truecolor` |
| B | dev-linux | tmux 3.6 inside A | `tmux-256color` | `truecolor` |
| C | dev-linux | tmux 3.6 inside A, `terminal-features ",xterm-kitty:RGB"` | `tmux-256color` | `truecolor` |
| D | dev-linux | GNU screen 4.09.01 inside A, UTF-8 | `screen` | `truecolor` |
| E | dev-linux | GNU screen 4.09.01 inside A, `defutf8 off`, `LANG=C` | `screen` | `truecolor` |
| F | mbp (Darwin 25.2.0, macOS 26.2) | kitty 0.45.0 over `ssh -tt` | `xterm-kitty` | *unset* |
| G | mbp | tmux 3.6a inside F | `tmux-256color` | `truecolor` |
| H | winserver (Windows Server 2025, 10.0.26100) | ConPTY / `conhost.exe` over OpenSSH | `xterm-256color` | *unset* |
| I | dev-linux over ssh from the iPad | Termius | `xterm-256color` | `truecolor` |
| J | dev-linux (`apps`, Linux 7.0.0-38) | kitty 0.45.0 | `xterm-kitty` | `truecolor` |
| K | dev-linux | tmux 3.7c inside J | `tmux-256color` | `truecolor` |
| L | dev-linux | GNU screen 4.09.01 inside J, UTF-8 | `screen` | `truecolor` |
| M | mbp (Darwin 25.2.0) | kitty 0.26.5, run on the mbp itself | `xterm-kitty` | `truecolor` |
| N | mbp | WezTerm 20240203-110809-5046fc22, `wezterm -n` | `xterm-256color` | `truecolor` |
| O | mbp | tmux 3.6a inside M | `tmux-256color` | `truecolor` |
| P | dev-linux (`apps`, Linux 7.0.0-38) | kitty 0.45.0 | `xterm-kitty` | `truecolor` |
| Q | dev-linux | tmux 3.7c inside P | `tmux-256color` | `truecolor` |
| R | dev-linux | GNU screen 4.09.01 inside P, UTF-8 | `screen` | `truecolor` |
| S | mbp (Darwin 25.2.0) | WezTerm 20240203-110809-5046fc22, `wezterm -n` | `xterm-256color` | `truecolor` |
| T | mbp | kitty 0.26.5, run on the mbp itself | `xterm-kitty` | `truecolor` |
| U | mbp | tmux 3.6a inside T | `tmux-256color` | `truecolor` |
| V | dev-linux over ssh from S | WezTerm 20240203-110809-5046fc22 | `xterm-256color` | *unset* |
| W | mbp | tmux 3.6a inside S | `tmux-256color` | `truecolor` |
| X | winserver (Windows Server 2025) | ConPTY / `conhost.exe` over OpenSSH, no terminal on the client side | `xterm-256color` | *unset* |
| Y | winserver | ConPTY / `conhost.exe` over OpenSSH, from the kitty of P | `xterm-256color` | *unset* |
| Z | dev-linux over ssh from winserver | `ssh.exe` (OpenSSH_for_Windows 9.5p2) on a ConPTY, no terminal in front of it | `xterm-256color` | *unset* |
| AA | dev-linux over ssh from winserver | Z, with the kitty of P in front of the ConPTY | `xterm-256color` | *unset* |
| AB | dev-linux over mosh from the mbp | mosh 1.4.0, with the kitty of T in front of `mosh-client` | `xterm-256color` | *unset* |

Termius on the iPad was out of reach for P to AB. Its answer to the version
query is not yet captured.

Recorded unavailable, on no assumption:

| Terminal | Why |
|---|---|
| xterm on dev-linux | not installed (`command -v xterm` empty); its modified-function-key encoding is covered by B/G, which emit the identical bytes |
| Terminal.app on mbp | no interactive Aqua session to drive. `osascript -e 'tell application "Terminal" to count windows'` returns `31:44: execution error: Terminal got an error: AppleEvent timed out. (-1712)` |
| Ghostty | not installed on dev-linux (`command -v ghostty` empty). Ghostty 1.3.1 is installed on the mbp and does not launch offline: Gatekeeper rejects it (`spctl`: `Unnotarized Developer ID`, no stapled ticket) |
| Windows Terminal (`wt.exe`) | no interactive desktop session on winserver; `WT_SESSION` unset. H captures the ConPTY underneath it, which is the layer that answers |

## A. kitty 0.45.0, dev-linux

```
sent:     \x1b[?2026$p\x1b[?u\x1b[48;2;1;2;3m\x1bP$qm\x1b\\\x1b[0m\r\xe2\x95\xad\x1b[6n\r\x1b[K\x1b[c
received: \x1b[?2026;2$y\x1b[?0u\x1bP1$r0;48:2:1:2:3m\x1b\\\x1b[1;2R\x1b[?62;52;c
hex:      1b 5b 3f 32 30 32 36 3b 32 24 79 1b 5b 3f 30 75 1b 50 31 24 72 30 3b
          34 38 3a 32 3a 31 3a 32 3a 33 6d 1b 5c 1b 5b 31 3b 32 52 1b 5b 3f 36
          32 3b 35 32 3b 63
```

Read as:

| Reply | Bytes | Means |
|---|---|---|
| DECRPM | `\x1b[?2026;2$y` | `Pd=2026`, `Pm=2` (set, currently reset). `is_sync_supported` accepts 1 and 2, so `sync = true` |
| kitty flags | `\x1b[?0u` | flags 0. The protocol is present and nothing is pushed yet; `kitty_kbd = true` |
| DECRQSS | `\x1bP1$r0;48:2:1:2:3m\x1b\\` | valid (`1$r`), whole SGR state echoed, **colon** separators, triple preserved -- `truecolor = true` |
| CPR | `\x1b[1;2R` | cursor at row 1, column 2: `╭` advanced exactly one cell |
| DA1 | `\x1b[?62;52;c` | class 62, and it is the last reply on the wire |

## B and C. tmux 3.6 inside kitty, dev-linux

Identical bytes with and without `set -as terminal-features ",xterm-kitty:RGB"`:

```
sent:     (as above)
received: \x1bP0$r\x1b\\\x1b[1;2R\x1b[?1;2;4c
hex:      1b 50 30 24 72 1b 5c 1b 5b 31 3b 32 52 1b 5b 3f 31 3b 32 3b 34 63
```

Read as:

| Reply | Bytes | Means |
|---|---|---|
| DECRPM | *absent* | `sync = false` |
| kitty flags | *absent* | `kitty_kbd = false` |
| DECRQSS | `\x1bP0$r\x1b\\` | `0$r` -- the terminal calls the request invalid. `truecolor_from_decrqss` requires the `1$r` prefix, so the probe answers nothing here |
| CPR | `\x1b[1;2R` | `╭` advanced one cell |
| DA1 | `\x1b[?1;2;4c` | class 1, last on the wire |

tmux answers `\x1b[?2026$p` from 3.7 and, from the same release, applies a
`\x1b[?2026h` and `\x1b[?2026l` pair written by the application in a pane
(tmux `CHANGES`, "CHANGES FROM 3.6b TO 3.7"). Releases 3.1 to 3.6b do
neither.

tmux declines the truecolor readback whether or not it is told the outer
terminal is RGB-capable. Inside tmux the probe cannot establish truecolor and
`COLORTERM` is the only signal left, and `0$r` is read as *no answer*
, distinct from an answer of "no": the hint decides only where the probe was
silent, and a declined request is silence about the color. An explicit answer;
`1$r` echoing a quantized setting; is a different fact and outranks the hint.

## D. GNU screen 4.09.01 inside kitty, UTF-8

```
received: \x1b[1;2R\x1b[?1;2c
hex:      1b 5b 31 3b 32 52 1b 5b 3f 31 3b 32 63
```

screen ignores DECRQSS entirely: no DCS comes back at all, and not even a `0$r`
rejection arrives. It also answers neither DECRPM nor the kitty query. Only CPR
and the DA1 fence arrive, and the fence is still last.

## E. GNU screen, `defutf8 off`, `LANG=C`

```
received: \x1b[1;3R\x1b[?1;2c
hex:      1b 5b 31 3b 33 52 1b 5b 3f 31 3b 32 63
```

The one capture whose CPR column differs. The same `\r` `╭` `\x1b[6n` sequence
lands the cursor at **column 3**, distinct from column 2: a terminal outside
UTF-8 mode does not draw one box-drawing cell for those three bytes, and the
column it reports says so. This is the discrimination the box-glyph probe
exists for, and it is the only signal in this whole matrix that separates E
from D; `TERM`, `COLORTERM` and every other reply are identical between them.

### What D and E show, and what they do not

The box-glyph probe is captured here on **one axis only: the locale**. E is a
terminal taken out of UTF-8 mode, and that is the whole of the difference
between the two captures. Every other emulator in this matrix, on all three
operating systems, advanced `╭` by exactly one cell while in UTF-8 mode, so the
population contains exactly one positive and one negative and they differ by
`defutf8`/`LANG` alone.

Unobserved, and beyond what this evidence covers:

- a UTF-8 terminal whose **font** lacks the glyph. None was captured; a tofu
  box or a fallback glyph may still advance one cell, in which case the CPR
  column says "fine" about a frame the user cannot read.
- a terminal whose **wcwidth** disagrees, drawing the glyph double-width. No
  capture here reports a column past 3.
- the emulators recorded unavailable above (Terminal.app, Windows Terminal,
  Termius), none of which contributed a box-glyph column.

So the probe discriminates, and answers vary by terminal; what it is *shown* to
detect is a terminal failing to decode UTF-8, which is narrower than the
general question "can this terminal draw a rounded border." A consumer that
treats a column of 2 as proof the border will render is extrapolating past
this capture set.

## F. mbp over ssh, terminal is kitty on dev-linux

```
received: \x1b[?2026;2$y\x1b[?0u\x1bP1$r0;48:2:1:2:3m\x1b\\\x1b[1;2R\x1b[?62;52;c
```

Byte-identical to A, from a shell on a different machine and a different
operating system, with ** `COLORTERM` unset**: `ssh` does not forward it. The
readback is the only thing on this login that knows the terminal renders 24-bit
color, which is exactly the case `QUERY_TRUECOLOR` was added for.

## G. tmux 3.6a on macOS inside F

```
received: \x1bP0$r\x1b\\\x1b[1;2R\x1b[?1;2;4c
```

Byte-identical to B, and the mirror image of F: here `COLORTERM=truecolor` is
set (tmux inherits the login environment) while the terminal answers that it
did *not* keep the 24-bit background. Environment and readback disagree in
opposite directions on this machine, one hop apart.

## H. Windows ConPTY over OpenSSH, winserver

PowerShell has no `stty`, so the equivalent harness reads decoded console keys
against a quiet-window stopwatch:

```powershell
$E = [char]27
$batch = $E+'[?2026$p' + $E+'[?u' + $E+'[48;2;1;2;3m' + $E+'P$qm' + $E+'\' +
         $E+'[0m' + "`r" + [char]0x256D + $E+'[6n' + "`r" + $E+'[K' + $E+'[c'
[Console]::Out.Write($batch); [Console]::Out.Flush()
$bytes = New-Object System.Collections.Generic.List[int]
$sw = [Diagnostics.Stopwatch]::StartNew()
while ($sw.ElapsedMilliseconds -lt 1500) {
  if ([Console]::KeyAvailable) {
    $k = [Console]::ReadKey($true); $bytes.Add([int]$k.KeyChar); $sw.Restart()
  }
}
```

```
received: \x1b[?2026;0$y\x1bP1$r0;48:2::1:2:3m\x1b\\\x1b[7;2R\x1b[?61;6;7;21;22;23;24;28;32;42c
hex:      1b 5b 3f 32 30 32 36 3b 30 24 79 1b 50 31 24 72 30 3b 34 38 3a 32 3a
          3a 31 3a 32 3a 33 6d 1b 5c 1b 5b 37 3b 32 52 1b 5b 3f 36 31 3b 36 3b
          37 3b 32 31 3b 32 32 3b 32 33 3b 32 34 3b 32 38 3b 33 32 3b 34 32 63
```

Read as:

| Reply | Bytes | Means |
|---|---|---|
| DECRPM | `\x1b[?2026;0$y` | `Pm=0` -- the mode is *not recognized*. `is_sync_supported` accepts only 1 and 2, so `sync = false`, correctly |
| kitty flags | *absent* | `\x1b[?u` is not understood; ConPTY passed it through to the screen, where it printed as `[?u` |
| DECRQSS | `\x1bP1$r0;48:2::1:2:3m\x1b\\` | valid, colon-separated, and carrying an **empty colour-space-id field**: `48:2::1:2:3`, the ITU-T T.416 spelling |
| CPR | `\x1b[7;2R` | row 7 (the harness had already printed seven lines), column 2. `╭` advanced one cell |
| DA1 | `\x1b[?61;...;42c` | class 61, last on the wire |

`48:2::1:2:3` is the separator detail a plan cannot invent, and it departs from
the form the shipped parser accepts. `truecolor_from_decrqss` splits on `;` and
`:` and looks for the five-element run `48, 2, 1, 2, 3`; this reply splits to
`0, 48, 2, "", 1, 2, 3`, whose every five-element window carries the empty
field, so a terminal that *does* render 24-bit color is read as one that does
not. Windows sets no `COLORTERM` either, so nothing else recovers it. Any
consumer of this capture owes the empty-field spelling an accepted form.

## I. Termius on the iPad, ssh to dev-linux

Captured by hand from the Termius session, with the same batch as A.

```
== host
  host:         apps
  uname:        Linux 7.0.0-31-generic
  TERM:         xterm-256color
  COLORTERM:    truecolor
  TERM_PROGRAM: <unset>
  TMUX:         <unset>
  LANG:         en_US.UTF-8
== received
  bytes:   12
  hex:     1b 5b 33 32 3b 32 52 1b 5b 3f 36 63
  escaped: \x1b[32;2R\x1b[?6c
```

Read as:

| Reply | Bytes | Means |
|---|---|---|
| DECRPM | *absent* | `\x1b[?2026$p` is not understood, so `sync = false` |
| kitty flags | *absent* | `\x1b[?u` is not understood |
| DECRQSS | *absent* | the SGR query is not understood; `COLORTERM=truecolor` is forwarded, and that is what recovers 24-bit colour |
| CPR | `\x1b[32;2R` | row 32, column 2. `╭` advanced one cell |
| DA1 | `\x1b[?6c` | class 6 (VT102), last on the wire |

Termius answers the two queries a VT102 answers and nothing else. The column
of 2 is the measurement `boxes_one_cell` in `crates/view-tui/src/paint/emit.rs`
takes at startup: on this terminal a run of box-drawing cells is addressed once,
at the run's start. The two-cell drawing commit `5e42c17a` records is the
nerd-font private-use icons, which this probe does not measure.

## J. kitty 0.45.0, dev-linux, with the graphics query

```
received: \x1b[?2026;2$y\x1b[?0u\x1bP1$r0;48:2:1:2:3m\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[1;2R\x1b[?62;52;c
hex:      1b 5b 3f 32 30 32 36 3b 32 24 79 1b 5b 3f 30 75 1b 50 31 24 72 30 3b
          34 38 3a 32 3a 31 3a 32 3a 33 6d 1b 5c 1b 5f 47 69 3d 33 31 3b 4f 4b
          1b 5c 1b 5b 31 3b 32 52 1b 5b 3f 36 32 3b 35 32 3b 63
```

A's bytes with one reply added in batch order: `\x1b_Gi=31;OK\x1b\\`, the
query's image id and `OK`, so `kitty_graphics = true`.

## K. tmux 3.7c inside J

```
received: \x1b[?2026;2$y\x1bP0$r\x1b\\\x1b[1;2R\x1b[?1;2c
hex:      1b 5b 3f 32 30 32 36 3b 32 24 79 1b 50 30 24 72 1b 5c 1b 5b 31 3b 32
          52 1b 5b 3f 31 3b 32 63
```

tmux swallows the APC and sends nothing for it, so `kitty_graphics = false`.
tmux 3.7c also answers DECRPM for mode 2026, which 3.6 in B did not.

## L. GNU screen 4.09.01 inside J, UTF-8

```
received: \x1b[1;2R\x1b[?1;2c
hex:      1b 5b 31 3b 32 52 1b 5b 3f 31 3b 32 63
```

Byte-identical to D. screen swallows the APC as well.

## M. kitty 0.26.5 on the mbp

```
received: \x1b[?2026;2$y\x1b[?0u\x1bP1$r48:2:1:2:3m\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[1;2R\x1b[?62;c
hex:      1b 5b 3f 32 30 32 36 3b 32 24 79 1b 5b 3f 30 75 1b 50 31 24 72 34 38
          3a 32 3a 31 3a 32 3a 33 6d 1b 5c 1b 5f 47 69 3d 33 31 3b 4f 4b 1b 5c
          1b 5b 31 3b 32 52 1b 5b 3f 36 32 3b 63
```

Launched from an ssh login on the mbp, drawing on the mbp's own display. The
older kitty answers the graphics query the way 0.45.0 does.

## N. WezTerm 20240203-110809-5046fc22 on the mbp

```
received: \x1b[?2026;2$y\x1bP0$r\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[1;2R\x1b[?65;4;6;18;22c
hex:      1b 5b 3f 32 30 32 36 3b 32 24 79 1b 50 30 24 72 1b 5c 1b 5f 47 69 3d
          33 31 3b 4f 4b 1b 5c 1b 5b 31 3b 32 52 1b 5b 3f 36 35 3b 34 3b 36 3b
          31 38 3b 32 32 63
```

Run with `-n`, so no user config is read. WezTerm answers the graphics query
with `OK` and declines the DECRQSS readback, so `truecolor` falls to
`COLORTERM`. The kitty keyboard query goes unanswered under WezTerm's default
configuration.

WezTerm reads no `U` key in a placement, so it draws no placeholder cells and
puts a placed picture at the cursor. view turns pictures off when the
terminal's answer to the version query names `WezTerm` (S and V). That answer
crosses an ssh login, where `TERM_PROGRAM` is unset (V). `TERM_PROGRAM` set to
`WezTerm`, which WezTerm sets in every shell it starts, decides only where no
answer to the version query came.

## O. tmux 3.6a inside M

```
received: \x1bP0$r\x1b\\\x1b[1;2R\x1b[?1;2;4c
hex:      1b 50 30 24 72 1b 5c 1b 5b 31 3b 32 52 1b 5b 3f 31 3b 32 3b 34 63
```

Byte-identical to G. A terminal that draws pictures behind tmux still reads as
one that does not, because tmux sends nothing back for the query.

## P. kitty 0.45.0, dev-linux, with the version query

```
received: \x1b[?2026;2$y\x1b[?0u\x1bP1$r0;48:2:1:2:3m\x1b\\\x1bP>|kitty(0.45.0)\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[1;2R\x1b[?62;52;c
hex:      1b 5b 3f 32 30 32 36 3b 32 24 79 1b 5b 3f 30 75 1b 50 31 24 72 30 3b
          34 38 3a 32 3a 31 3a 32 3a 33 6d 1b 5c 1b 50 3e 7c 6b 69 74 74 79 28
          30 2e 34 35 2e 30 29 1b 5c 1b 5f 47 69 3d 33 31 3b 4f 4b 1b 5c 1b 5b
          31 3b 32 52 1b 5b 3f 36 32 3b 35 32 3b 63
```

J's bytes with one reply added in batch order: `\x1bP>|kitty(0.45.0)\x1b\\`,
the XTVERSION answer, ahead of the graphics `OK`. 83 bytes.

## Q. tmux 3.7c inside P

```
received: \x1b[?2026;2$y\x1bP0$r\x1b\\\x1bP>|tmux 3.7c\x1b\\\x1b[1;2R\x1b[?1;2c
hex:      1b 5b 3f 32 30 32 36 3b 32 24 79 1b 50 30 24 72 1b 5c 1b 50 3e 7c 74
          6d 75 78 20 33 2e 37 63 1b 5c 1b 5b 31 3b 32 52 1b 5b 3f 31 3b 32 63
```

tmux answers the version query with its own name, `tmux 3.7c`. The rest is K's
bytes. 46 bytes.

## R. GNU screen 4.09.01 inside P, UTF-8

```
received: \x1b[1;2R\x1b[?1;2c
hex:      1b 5b 31 3b 32 52 1b 5b 3f 31 3b 32 63
```

Byte-identical to D and L. screen sends nothing for the version query, so under
screen `TERM_PROGRAM` decides. 13 bytes.

## S. WezTerm 20240203-110809-5046fc22 on the mbp, with the version query

```
received: \x1b[?2026;2$y\x1bP0$r\x1b\\\x1bP>|WezTerm 20240203-110809-5046fc22\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[1;2R\x1b[?65;4;6;18;22c
hex:      1b 5b 3f 32 30 32 36 3b 32 24 79 1b 50 30 24 72 1b 5c 1b 50 3e 7c 57
          65 7a 54 65 72 6d 20 32 30 32 34 30 32 30 33 2d 31 31 30 38 30 39 2d
          35 30 34 36 66 63 32 32 1b 5c 1b 5f 47 69 3d 33 31 3b 4f 4b 1b 5c 1b
          5b 31 3b 32 52 1b 5b 3f 36 35 3b 34 3b 36 3b 31 38 3b 32 32 63
```

N's bytes with the XTVERSION answer added ahead of the graphics `OK`:
`\x1bP>|WezTerm 20240203-110809-5046fc22\x1b\\`. The name is the text before
the first space. 90 bytes.

## T. kitty 0.26.5 on the mbp, with the version query

```
received: \x1b[?2026;2$y\x1b[?0u\x1bP1$r48:2:1:2:3m\x1b\\\x1bP>|kitty(0.26.5)\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[1;2R\x1b[?62;c
hex:      1b 5b 3f 32 30 32 36 3b 32 24 79 1b 5b 3f 30 75 1b 50 31 24 72 34 38
          3a 32 3a 31 3a 32 3a 33 6d 1b 5c 1b 50 3e 7c 6b 69 74 74 79 28 30 2e
          32 36 2e 35 29 1b 5c 1b 5f 47 69 3d 33 31 3b 4f 4b 1b 5c 1b 5b 31 3b
          32 52 1b 5b 3f 36 32 3b 63
```

M's bytes with `\x1bP>|kitty(0.26.5)\x1b\\` added. 78 bytes.

## U. tmux 3.6a inside T

```
received: \x1bP0$r\x1b\\\x1bP>|tmux 3.6a\x1b\\\x1b[1;2R\x1b[?1;2;4c
hex:      1b 50 30 24 72 1b 5c 1b 50 3e 7c 74 6d 75 78 20 33 2e 36 61 1b 5c 1b
          5b 31 3b 32 52 1b 5b 3f 31 3b 32 3b 34 63
```

O's bytes with tmux's own name added. 37 bytes.

## V. WezTerm on the mbp, ssh to dev-linux

```
received: \x1b[?2026;2$y\x1bP0$r\x1b\\\x1bP>|WezTerm 20240203-110809-5046fc22\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[1;2R\x1b[?65;4;6;18;22c
hex:      1b 5b 3f 32 30 32 36 3b 32 24 79 1b 50 30 24 72 1b 5c 1b 50 3e 7c 57
          65 7a 54 65 72 6d 20 32 30 32 34 30 32 30 33 2d 31 31 30 38 30 39 2d
          35 30 34 36 66 63 32 32 1b 5c 1b 5f 47 69 3d 33 31 3b 4f 4b 1b 5c 1b
          5b 31 3b 32 52 1b 5b 3f 36 35 3b 34 3b 36 3b 31 38 3b 32 32 63
```

Taken on the mbp with this command:

```
wezterm -n start --always-new-process -- ssh -tt apps sh '<harness>'
```

The login on dev-linux has `TERM_PROGRAM` and `COLORTERM` unset, and the bytes
are S's: the name crosses ssh. 90 bytes.

## W. tmux 3.6a inside S

```
received: \x1bP0$r\x1b\\\x1bP>|tmux 3.6a\x1b\\\x1b[1;2R\x1b[?1;2;4c
hex:      1b 50 30 24 72 1b 5c 1b 50 3e 7c 74 6d 75 78 20 33 2e 36 61 1b 5c 1b
          5b 31 3b 32 52 1b 5b 3f 31 3b 32 3b 34 63
```

Byte-identical to U. A WezTerm under tmux reads as tmux, and tmux sends nothing
back for the graphics query. 37 bytes.

## X. Windows ConPTY over OpenSSH, winserver, with the version query

The harness is H's with `$E+'[>0q'` added after `$E+'[0m'`, run from a shell
with no terminal on the client side.

```
received: \x1b[?2026;0$y\x1bP1$r0;48:2::1:2:3m\x1b\\\x1b[1;2R\x1b[?61;6;7;21;22;23;24;28;32;42c
hex:      1b 5b 3f 32 30 32 36 3b 30 24 79 1b 50 31 24 72 30 3b 34 38 3a 32 3a
          3a 31 3a 32 3a 33 6d 1b 5c 1b 5b 31 3b 32 52 1b 5b 3f 36 31 3b 36 3b
          37 3b 32 31 3b 32 32 3b 32 33 3b 32 34 3b 32 38 3b 33 32 3b 34 32 63
```

H's replies, with the cursor on row 1. ConPTY sends nothing for the version
query. It passes `\x1b[?u` and `\x1b[>0q` through to the client side as output.
69 bytes.

## Y. Windows ConPTY under the kitty of P

The same harness, run from the dev-linux kitty, so a terminal on the client side
receives what ConPTY passes through.

```
received: \x1b[?2026;0$y\x1bP1$r0;48:2::1:2:3m\x1b\\\x1b[1;2R\x1b[?61;6;7;21;22;23;24;28;32;42c\\
hex:      1b 5b 3f 32 30 32 36 3b 30 24 79 1b 50 31 24 72 30 3b 34 38 3a 32 3a
          3a 31 3a 32 3a 33 6d 1b 5c 1b 5b 31 3b 32 52 1b 5b 3f 36 31 3b 36 3b
          37 3b 32 31 3b 32 32 3b 32 33 3b 32 34 3b 32 38 3b 33 32 3b 34 32 63
          5c
```

kitty answers the version query ConPTY passed through, and what reaches the
program of that answer is one `\` after the DA1 fence. The batch without
`\x1b[>0q`, run the same way twice, receives X's 69 bytes and no `\`. 70 bytes.

## Z. dev-linux over ssh from a Windows ssh client

`ssh.exe` on winserver runs on the ConPTY its own ssh login gives it, and
connects to dev-linux, where the harness runs. Nothing on the far side of that
ConPTY answers anything.

```
received: \x1b[?2026;0$y\x1bP1$r0;48:2::1:2:3m\x1b\\\x1b[1;2R\x1b[?61;6;7;21;22;23;24;28;32;42c
hex:      1b 5b 3f 32 30 32 36 3b 30 24 79 1b 50 31 24 72 30 3b 34 38 3a 32 3a
          3a 31 3a 32 3a 33 6d 1b 5c 1b 5b 31 3b 32 52 1b 5b 3f 36 31 3b 36 3b
          37 3b 32 31 3b 32 32 3b 32 33 3b 32 34 3b 32 38 3b 33 32 3b 34 32 63
```

Byte-identical to X, on both of two runs. ConPTY answers DECRPM, DECRQSS, CPR
and the fence itself, and passes `\x1b[?u` and `\x1b[>0q` through to its client
side, where nothing answers them. No `\` arrives. 69 bytes.

## AA. Z with the kitty of P in front

The same command, run from the dev-linux kitty, so a terminal sits in front of
the ConPTY that `ssh.exe` reads its input from.

```
received: \x1b[?2026;0$y\x1bP1$r0;48:2::1:2:3m\x1b\\\x1b[1;2R\x1b[?61;6;7;21;22;23;24;28;32;42c\x1b[?0u\x1bP>|kitty(0.45.0)\x1b\\
hex:      1b 5b 3f 32 30 32 36 3b 30 24 79 1b 50 31 24 72 30 3b 34 38 3a 32 3a
          3a 31 3a 32 3a 33 6d 1b 5c 1b 5b 31 3b 32 52 1b 5b 3f 36 31 3b 36 3b
          37 3b 32 31 3b 32 32 3b 32 33 3b 32 34 3b 32 38 3b 33 32 3b 34 32 63
          1b 5b 3f 30 75 1b 50 3e 7c 6b 69 74 74 79 28 30 2e 34 35 2e 30 29 1b
          5c
```

Z's 69 bytes, then kitty's own answers to the two queries ConPTY passed
through: its keyboard flags and its version, whole, after the fence. Both runs
received the same 93 bytes. In Y the same answer reached PowerShell's console
key reader as one `\`; `ssh.exe` forwards it intact.

Read by read, with a script on dev-linux that logs each `read()` of its tty and
when it returned, the batch arrives in two reads on all three runs:

```
   1.6 ms  16 b'\x1b[?2026;0$y\x1bP1$r'
   6.1 ms  77 b'0;48:2::1:2:3m\x1b\\\x1b[1;2R\x1b[?61;6;7;21;22;23;24;28;32;42c\x1b[?0u\x1bP>|kitty(0.45.0)\x1b\\'
```

ConPTY's DECRQSS answer is cut after `ESC P 1 $ r`, and kitty's two answers
arrive in the read that carries ConPTY's fence.

Keys through the same chain, sent to the front kitty with
`kitten @ send-key escape a alt+shift+p shift+enter ctrl+left`, after the script
pushed kitty's keyboard protocol (`\x1b[>5u`) and on a run where it pushed
nothing:

| run | flags answer | key bytes |
|---|---|---|
| kitty on dev-linux, pushed | `\x1b[?5u` | `\x1b[27ua\x1b[112;4u\x1b[13;2u\x1b[1;5D` |
| the AA chain, pushed | `\x1b[?5u` | the same 27 bytes |
| the AA chain, nothing pushed | `\x1b[?0u` | `\x1ba\x1b[112;4u\r\x1b[1;5D` |

The push reaches kitty through ConPTY, and its key reports come back byte for
byte. With nothing pushed, ConPTY writes Alt+Shift+P as a key report of its own
and Shift+Enter arrives as a bare `\r`. A second pushed run arrived in two
reads, cut after an `ESC`:

```
1527.8 ms  15 b'\x1b[27ua\x1b[112;4u\x1b'
1562.6 ms  12 b'[13;2u\x1b[1;5D'
```

## AB. mosh from the kitty of T to dev-linux

`mosh-client` 1.4.0 on the mbp, in kitty 0.26.5, and `mosh-server` on
dev-linux, where the harness runs.

```
received: \x1b[2;2R\x1b[?62c
hex:      1b 5b 32 3b 32 52 1b 5b 3f 36 32 63
```

`mosh-server` is the terminal the program talks to. It answers the
cursor-position question and the fence itself, and sends nothing for DECRPM,
the keyboard flags, DECRQSS, the version or the graphics query. None of the
batch reaches kitty, so nothing of kitty's arrives before the fence or behind
it. 12 bytes.

## AC. tmux 3.7c inside P, allow-passthrough on

A pane of tmux 3.7c, started with `set -g allow-passthrough on` alone, in the
kitty of P. Inside a tmux pane the batch carries the graphics query and the
placeholder feature query a second time, each wrapped for tmux, behind the bare
graphics query:

```
sent:     \x1b[?2026$p\x1b[?u\x1b[48;2;1;2;3m\x1bP$qm\x1b\\\x1b[0m\x1b[>0q\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1bPtmux;\x1b\x1b_Gi=34,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\x1b\\\x1b\\\x1bPtmux;\x1b\x1b_Ga=q,i=33,e=T,U=1\x1b\x1b\\\x1b\\\r\xe2\x95\xad\x1b[6n\r\x1b[K\x1b[c
received: \x1b[?2026;2$y\x1bP0$r\x1b\\\x1bP>|tmux 3.7c\x1b\\\x1b[1;2R\x1b[?1;2c\x1b_Gi=34;OK\x1b\\
hex:      1b 5b 3f 32 30 32 36 3b 32 24 79 1b 50 30 24 72 1b 5c 1b 50 3e 7c 74
          6d 75 78 20 33 2e 37 63 1b 5c 1b 5b 31 3b 32 52 1b 5b 3f 31 3b 32 63
          1b 5f 47 69 3d 33 34 3b 4f 4b 1b 5c
```

Q's bytes, then kitty's `OK` to the wrapped graphics query under image id 34,
after tmux's own fence. tmux drops the bare graphics query under id 31, and
kitty 0.45.0 sends nothing for the feature query. 58 bytes.

## Pictures through tmux

Recorded with tmux 3.7c on dev-linux. A pty stood in for the terminal tmux
runs in and kept every byte tmux wrote to it. The wrap is `ESC P tmux ;`, the
command with every `ESC` written twice, and `ESC \`. It costs 11 bytes per
command.

With `allow-passthrough off`, tmux drops the whole wrapped command, and only
its own fence answer reaches the pane. With `on` or `all`, the terminal behind
tmux receives the command unwrapped. A transmission in two chunks and a
placement for placeholder cells, each wrapped on its own, arrived as:

```text
\x1b_Ga=t,f=32,s=2,v=2,i=66,q=2,m=1;CgoKCgoKCgoK\x1b\\
\x1b_Gm=0,q=2;CgoKCgoKCg==\x1b\\
\x1b_Ga=p,U=1,i=66,p=8196,c=2,r=1,q=2\x1b\\
```

From a pane whose window is not the current one, tmux drops the command under
`on` and passes it on under `all`. tmux keeps the underline colour a
placeholder cell carries its placement in only for a terminal whose terminfo
entry or terminal features give it `Setulc`, and the 24-bit foreground that
names the picture only for one with `setrgbf`, `Tc` or `RGB`.

tmux 3.7c writes its terminal neither wrapped query when it reads them in the
same read as the pane's alternate-screen entry. Twelve launches of view as the
command of `new-session` ran under `tmux -vv`, six of them on a busy host. In
eight, one read held view's `\x1b[?1049h` and both wrapped queries, and the
terminal received neither. In the other four the entry came in an earlier read
and the terminal received both. tmux's log of a dropped pair, with the middle
of the first line cut out, and then of a pair it passed on:

```text
input_parse_buffer: %0 ground, 277 bytes: \033[?1049h\033[?2004h\033[?2026$p (cut) \033Ptmux;\033\033_Gi=34,s=1,v=1,a=q,t=d,f=24;AAAA\033\033\\\033\\ (cut)
input_dcs_dispatch: "tmux;\033_Gi=34,s=1,v=1,a=q,t=d,f=24;AAAA\033\\"
input_dcs_dispatch: "tmux;\033_Ga=q,i=33,e=T,U=1\033\\"
server_client_check_redraw: redrawing pane %0
```

```text
input_parse_buffer: %0 ground, 261 bytes: \033[?2026$p\033[?u\033[48;2;1;2;3m (cut)
input_dcs_dispatch: "tmux;\033_Gi=34,s=1,v=1,a=q,t=d,f=24;AAAA\033\\"
/dev/pts/14: \033_Gi=34,s=1,v=1,a=q,t=d,f=24;AAAA\033\\
input_dcs_dispatch: "tmux;\033_Ga=q,i=33,e=T,U=1\033\\"
/dev/pts/14: \033_Ga=q,i=33,e=T,U=1\033\\
```

view writes the two wrapped queries again 50, 200, 650 and 2000 ms after its
probe hands the terminal over, while the graphics one stands unanswered. An
answer under either id is read whenever it arrives, also after the 400 ms in
which every other answer is read. A focus gain or a resize starts the four
repeats over once they are spent, up to four times. The pair is 78 bytes.
Nothing is written while the terminal is lent to another program or paint is
held, and the repeats still owed are counted from the end of that.

Past the 400 ms an answer under either id is read between keys and is pasted
text inside a bracketed paste. An answer a read cut behind its whole head
(`\x1b_Gi=34` or `\x1b_Gi=33`) waits one key timeout for its end with the
bytes behind it, up to 128 bytes from its `\x1b`. Then what the first read
brought of it is dropped, the bytes behind that are read as keys, and the end
of the answer is dropped where it arrives in the next 400 ms. A run cut before
the head is whole (`\x1b_G`, `\x1b_Gi=3`) waits one key timeout and is then
read as the keys it spells. `\x1b_` alone is Alt+`_` at once.

tmux keeps the name each attached terminal gives itself. For the kitty of P,
`#{client_termtype}` is `kitty(0.45.0)`. tmux asks a terminal for its name as
it attaches, with `\x1b[>q`, so a pane started by `new-session` from that
terminal can read an empty name for a moment.

`show-messages -T` lists what tmux writes each attached terminal, read from its
terminfo entry and its terminal features. Under `TERM=xterm-kitty` the entry
has `Setulc` and `Tc`, with `#{client_termfeatures}` naming no `usstyle`, and
tmux wrote the cells as `\x1b[38:2:0:0:66m\x1b[58:2:0:32:5m`. Under
`TERM=xterm-256color` with `COLORTERM=truecolor` it has `setrgbf` and no
`Setulc`. Under `TERM=screen-256color` with `COLORTERM` unset it has neither,
and tmux wrote the same cell's foreground as `\x1b[38;5;17m`. The answer a
tmux 3.7c server gave the pictures read with those three attached is
`scripts/test-fixtures/tmux-terminals/pictures-read.txt`.

In the kitty of P, placeholder cells drawn through tmux showed the picture in
the pane's own cells, and a window switch hid it with the pane. On switching
back, tmux wrote the cells again, and kitty 0.45.0 drew nothing on the render
that first met them. It drew the picture on the next output in the pane.

A pty that answered the wrapped graphics query `OK` and tmux's version
question with `WezTerm 20240203-110809-5046fc22`, with `usstyle` set for its
`TERM`, got 4 graphics queries and no transmission or placement from a view
opening a picture, and the pane showed half blocks.

## What a terminal that does not support this answers

Four distinct negatives are on the wire above, and they are not
interchangeable:

| Shape | Seen on | What it means |
|---|---|---|
| no reply at all | DECRPM and kitty on B/C/D/E; kitty on H; graphics on K/L/O; version on R/X/Z; everything but CPR and DA1 on AB | the query was swallowed. It says nothing about the capability, only that the terminal will not answer |
| `\x1bP0$r\x1b\\` | DECRQSS on B/C/G | an explicit "invalid request": the terminal parsed the readback and declined it |
| `\x1b[?2026;0$y` | DECRPM on H | an explicit "mode not recognized", `Pm=0`, distinct from `Pm=1`/`Pm=2` |
| a *different* CPR column | E versus D | the query was answered and the answer differs: the glyph did not occupy one cell |

The probe discriminates in this population: A/F answer DECRQSS affirmatively
with the triple intact, B/C/G answer it negatively, D/E ignore it, and the
box-glyph column separates E from D where nothing else does. The box-glyph
half of that is bounded to the locale axis; see "What D and E show, and what
they do not" above for what stays unobserved.

## The DA1 fence answers last

Every capture but Y and AA ends with the DA1 reply, on every terminal and all
three operating systems, including the two where most of the batch went
unanswered. In Y and AA, ConPTY answers the fence itself, and the answers of the
terminal in front of it arrive behind the fence. In Y that is one `\`. In AA,
which is view's case of a unix host reached from a Windows ssh client, it is
the terminal's keyboard flags and its whole version answer. With no answering
terminal in front (Z), nothing follows the fence. Under mosh (AB),
`mosh-server` answers the fence, and nothing follows it. view runs no probe on
Windows.

view reads answers for 400 ms after the probe hands the terminal over, whether
the fence arrived or not. An answer read in that time is used the way an answer
read before the fence is. ConPTY answers the fence with the same parameters in
H and X to AA, `61;6;7;21;22;23;24;28;32;42`, and behind ConPTY's fence none of
an answer's bytes reach nvim as keys, wherever a read cuts it. Behind a fence
the terminal answered itself, a run a keyboard can also send waits nvim's key
timeout and is then typed. Those runs are `ESC`, `ESC [`, `ESC P`, `ESC P >`,
`ESC P 1`, `ESC P 1 $`, `ESC _`, `ESC _ G`, `ESC _ G i`, `ESC _ G i =` and
`ESC _ G i = 3`.

Behind ConPTY's fence, and while the fence is owed, such a run is held until
the 400 ms pass. A held run whose next read comes more than the key timeout
after it is typed as the keys it spells, unless that read completes an answer
with it. A run that arrived one byte per read is typed when the next single
byte comes more than the key timeout after it, whatever the two would open
together. With a key timeout of 0, an answer arriving one byte per read is
typed. Escape then `:` typed 80 ms apart reaches nvim as Escape and `:`
under the default 50 ms key timeout.

An answer still cut when the 400 ms pass gets one key timeout more for its
tail. A key typed in that time behind a cut DCS or APC answer (`ESC P`,
`ESC _`) is dropped with it when the string can carry the byte: a letter,
Enter, Ctrl-C, Backspace or a lone Escape. An Escape with another key behind it
ends the string, and the key is typed. Behind a cut `ESC [ ?` answer every key
is typed. A tail later than the 400 ms and that one key timeout is typed.

## A keypress that is a CPR reply

The residue contract rests on "a keyboard cannot produce `\x1b[?`", which holds
for the private-CSI and DCS arms. CPR has no such protection: its grammar
`\x1b[Pr;PcR` is also what a modified `F3` looks like. Captured side by side:

| Source | Bytes | Emulator |
|---|---|---|
| CPR, cursor at row 1 column 2 | `\x1b[1;2R` | A, B, C, D, F, G |
| `Shift-F3` | `\x1b[1;2R` | B (dev-linux tmux), G (mbp tmux) |
| `Ctrl-F3` | `\x1b[1;5R` | B, G |
| `F3` unmodified | `\x1bOR` | A, B, G |
| `Shift-F3` | `\x1b[13;2~` | A (kitty) |
| `Ctrl-F3` | `\x1b[13;5~` | A (kitty) |

`Shift-F3` under tmux and a CPR reply from a cursor on row 1 column 2 are the
same six bytes. Not similar: identical, on both hosts, verbatim. No parser can
separate them from the byte stream alone.

What does separate them is where they arrive. Two facts from these captures
bound the ambiguity:

- The collision needs `Pr` to be the modifier-encoding row, which is always
  `1`. H's CPR at `\x1b[7;2R` collides with nothing, because no function key
  encodes row 7. The ambiguity is confined to a cursor parked on row 1.
- kitty does not encode modified `F3` in the CPR grammar at all (`\x1b[13;2~`),
  so the collision is a property of the terminal's key encoding, distinct from
  CPR.

The reading for anything decoding this: a `\x1b[1;PcR` arriving inside a
probe window that asked a CPR question is the CPR answer; the same bytes
outside that window are a keypress. A keyboard can produce this shape, and
these captures show it.

Outside the window the keypress gets the name nvim gives it under the same
`TERM`. `\x1b[1;2R` is `<F15>` under `tmux-256color` and `xterm-256color`,
whose entries list it as `kf15`. Under a `TERM` whose entry lists no such key
it is `<S-F3>`.

## What the captures oblige

1. `48:2::1:2:3` must parse as truecolor. The empty colour-space-id field is
   what a current Windows ConPTY sends, and the `truecolor_from_decrqss`
   shipped when this was captured rejected it. It now drops empty fields before
   matching, and capture H's reply is a row of that function's table test.
2. The box-glyph probe's signal is the CPR **column**. D and E both answer,
   and only the column differs. A column of 2 is the terminal's own advance
   after `╭`, and view writes a run of box-drawing cells on that advance with
   one cursor move at the run's start. A terminal that draws the glyph two
   cells wide while it reports a column of 2 is unobserved. Termius, the one
   terminal recorded drawing private-use icons two wide (commit `5e42c17a`),
   answers `\r╭\x1b[6n` with a column of 2 (I), so its borders take the
   one-move-per-run path. A font that lacks the glyph is unobserved as well,
   so a column of 2 says nothing about whether the border is legible.
3. `Pm=0` on DECRPM is a real answer meaning unsupported, distinct from a
   missing one. Treating "no reply" and `;0$y` alike loses the distinction H
   provides.
4. Nothing arrives after the DA1 fence except behind a ConPTY with an
   answering terminal in front of it (Y, AA). mosh answers the fence itself and
   passes nothing behind it (AB). ConPTY's own fence parameters
   name it, so a session behind it holds every run that may open an answer
   until the 400 ms pass.
5. `\x1b[1;2R` is not unambiguously a CPR reply. Anything asserting it is
   contradicts B and G.
6. The version answer names the terminal across ssh (V), where `TERM_PROGRAM`
   is unset, and names tmux under tmux (Q, U, W). A WezTerm under tmux reads as
   tmux.
