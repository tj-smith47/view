# view doctor

`view doctor` lists what view finds on this machine: the config it reads, the
editor it runs, what the terminal can show, which of view's own features are
on, the agent, the media player, the browser, the ssh client and the
environment variables view reads. Each row that needs attention carries the line
that fixes it. `view doctor --remote host` checks another machine before you
open a session on it.

```sh
view doctor
view doctor config
view doctor engine --nvim-bin /opt/nvim/bin/nvim
view doctor --clean
view doctor --remote ada@mbp
```

The word `doctor` comes first. view's own flags follow it, before or after the
section word, and change the report the way they change a session: `--config`
names the file it reads, `--clean` reads no config at all, `--nvim-bin` names
the editor, `--tier` names the terminal's level. The report starts no session,
and the editor it asks for a version reads no config.

The flags that reach another session or another report do not combine with
`doctor`: `--connect`, `--list`, `--kill`, `--print-caps` and
`--print-clipboard`. Each is refused with status 2. `--ssh-port` and `--ssh-opt`
go with `--remote`, and are refused with status 2 without it. A `--remote` that
is a section word is refused with status 2 as well: the section word comes
first, as in `view doctor engine --remote HOST`.

`doctor` is a command only as the first word. A file named `doctor` opens with
`view ./doctor` or `view -- doctor`.

## Sections

One word after `doctor` prints one section:

| Word | Section |
|---|---|
| `config` | the config file and every key, each with the layer that set it |
| `engine` | the editor view runs, its version and its profile |
| `terminal` | what the terminal can show |
| `features` | the parts of the screen view draws, each on or off |
| `ai` | the agent, what it needs to run and the protocol view speaks |
| `media` | the player, libmpv, where video plays and the sound outputs |
| `browser` | the browser the browser tile starts |
| `remote` | the ssh client, and the machine `--remote` names |
| `variables` | every environment variable view reads |

With no word, the report prints all nine and then the Try lines. Any other word
is refused with the list above, and the run exits with status 2.

## Verdicts

| Word | Meaning |
|---|---|
| `ok` | as it should be |
| `note` | worth knowing, with nothing to fix |
| `warn` | it works, and something is likely to go wrong |
| `PROBLEM` | something view needs is missing or broken |

A row that is not `ok` has a line under it saying what to do. A command to run
stands whole on a line of its own under that. A row ending in `predicted` states
what a session would decide, worked out from the config and the machine. Every
other row was read from the machine. A key no flag, variable or file set reads
`default`.

The last line counts the warnings and then the problems, and names the rows that
carry them.

## Exit status

Status 2 means the command line is wrong, and 1 means the report found a
problem. `view --print-caps` exits the same way.

| Status | When |
|---|---|
| `0` | no row is a problem |
| `1` | a row is a problem |
| `2` | the command line is wrong |

## Config

| Row | What it means | What to do |
|---|---|---|
| `file` | the `view.toml` this run reads, `(not there)` when there is none, or `none` under `--clean` | a `PROBLEM` names the line and column the file cannot be read at, and view ignores the whole file until that line is fixed |
| `file` from `--config` | the file `--config` names is not there, and a session refuses to start | name a file that exists, or leave `--config` out |
| `unknown name` | a table or key `view.toml` writes that view does not read, with the closest name view reads when one is close | correct or remove it. view skips it and uses the rest of the file |
| a key | a key a flag, a `VIEW_*` variable or the file set, with that layer after it | |
| `keys.desktop_modifier` | the modifier the desktop keys use, decided by the terminal's keyboard support | |
| `notice` | a value view set aside this session, in its own words, ending on the edit that clears it | |

The keys still at their defaults are counted under the rows.
`view doctor config` lists every key, and its report opens like this:

```text
view 0.0.1 doctor

Config
  ok       file                                 ~/.config/view/view.toml
  ok       ui.tier                              auto                              default
  ok       ui.theme                             auto                              default
  ok       ui.panes                             tiles                             config file
  ok       ui.gaps                              true                              default
```

## Engine

| Row | What it means | What to do |
|---|---|---|
| `editor` | the editor a session runs, and what chose it: `bundled`, the layer that named it, or `PATH` | a `PROBLEM` means that editor is not there: the line under it says what to change for the flag, variable or file that named it |
| `version` | the version the editor reports when started and asked | a `warn` means the editor is another version than the one view is tested with. For an editor on `PATH`, install that version or name one with `--nvim-bin`. For the editor view ships, reinstall view. A development build counts as another version |
| `nvim on PATH` | an `nvim` on `PATH` that view does not run, with the command that runs it | |
| `profile` | the `NVIM_APPNAME` the editor runs under | |
| `layout` | `multigrid`, or `single grid` under `[engine] single_grid` | |

A named editor of another version is a `note`, since you chose it. An editor
that is there and gives no version is a `PROBLEM`: `the editor did not answer`
when it started and gave no answer in time, `could not be started` with the
error otherwise.

## Terminal

| Row | What it means | What to do |
|---|---|---|
| `level` | `full`, `standard` or `basic`, and how it was reached | a `warn` means asking the terminal failed: name the level with `--tier` |
| one row per capability | what the terminal answered | |
| `pictures and video` | `pixels` in a terminal that speaks the kitty graphics protocol, `half blocks` elsewhere | |
| `cell size` | the size of one cell in pixels, as the terminal reports it | |
| `tmux` | inside tmux only: whether tmux passes a copy on to the terminal attached to it | a `warn` or a `note` names the line that fixes it, such as `tmux set -as terminal-features ',vt100:clipboard'` |
| `tmux pictures` | inside tmux only: whether pictures and video draw in view's pane | a `note` names why they do not and the line that changes it, such as `tmux set -g allow-passthrough on` |
| `tmux focus` | inside tmux with `focus-events` off only: what view misses when you switch back to its window | the `note` names `tmux set -g focus-events on` |

The terminal is asked whenever the run has one, also when the report itself goes
to a pipe or a file. A run with no terminal at all, such as a CI job or an ssh
command without one, reads every row from the environment and marks it
`predicted`. A capability a variable decided names that variable.

Inside tmux 3.2 or later, a copy in view goes through tmux itself, the way
nvim's own clipboard provider copies there. tmux passes it on to one terminal,
the one attached to the session that was typed in last, whatever
`set-clipboard` says. The row is `ok`, or a `note` when tmux reports no
`clipboard` feature for that terminal, with the line that adds the feature.
When tmux does not say which terminal was typed in last, the note names each
terminal that lacks the feature. tmux also passes a copy on to a terminal whose
terminfo entry has `Ms`, and reports no feature for it. In a session with no
terminal attached the row names the version alone. A tmux whose version does
not say whether it takes the copy, such as `openbsd-6.8`, makes the row
`predicted`, and the first copy decides.

tmux sends a copy that goes through it with an empty selection, `\e]52;;`, as
it does for nvim's provider and for its own copy mode. A terminal that reads an
empty selection as its primary selection puts the copy there, and `"*` and `"+`
reach the same place. This line has tmux name the clipboard in each copy it
sends, and an escape it passes on with `set-clipboard on` then names the
clipboard beside its own selection:

```text
tmux set -as terminal-overrides ',*:Ms=\E]52;c%p1%s;%p2%s\007'
```

Inside tmux running in tmux, the row describes the inner server. The outer
server passes the copy on to its own terminal only with `set-clipboard on`.

When `TMUX` is set in a terminal other than the tmux pane `TMUX_PANE` names,
such as a terminal started from a tmux pane, a copy goes to that terminal as an
escape, and the row is a `note` that says so. With `TMUX` set and no
`TMUX_PANE`, a copy goes as an escape too.

An older tmux takes a copy from view as an escape. It passes the escape on only
when `set-clipboard` is `on`, and the row names the version and the setting.
With `external` or `off` the row is a `warn`. It is a `note` when view opens the
clipboard of a display outside an ssh login, where a copy goes to that
clipboard. Over ssh with a display, a copy goes to the display `DISPLAY` names
and the terminal you type in gets none. The row is then a `warn` that says both.
With no `tmux` on `PATH`, a copy goes as an escape too, and the row is a `note`
that says so.

A row that says tmux could not be read, gave an empty answer or answered a value
view does not know names the line that shows the setting. In tmux 3.7c left at
its default:

```text
  ok       tmux                a copy goes through tmux 3.7c
  note     tmux pictures       allow-passthrough is off
           tmux keeps pictures from the terminal it runs in, so view draws them
           in half blocks. The line below lets it through, and the same line
           without tmux in ~/.tmux.conf keeps it that way
             tmux set -g allow-passthrough on
```

Inside tmux 3.3 or later, pictures and video draw in view's pane when tmux's
`allow-passthrough` is `on` or `all`, the terminal behind tmux answers view's
pictures question through tmux, and every terminal attached to the tmux server
passes. A terminal passes when tmux holds a name for it of a terminal that
draws pictures in place, and tmux writes it both colours a picture cell
carries: the 24-bit foreground and the underline colour. kitty passes with
tmux's own settings. A terminal that answers the placeholder question with
`U=1` stands in for its own name when it is the only one attached. Every
terminal attached to the server counts, also one that shows another session.

The `tmux pictures` row is `ok` when pictures draw. Otherwise pictures and video
show as half blocks, and the row is a `note` that names why and the line that
changes it:

| why | line under the row |
|---|---|
| `allow-passthrough` is off | `tmux set -g allow-passthrough on` |
| tmux writes a terminal 256 colours | `tmux set -as terminal-features ',<TERM>:RGB'` |
| tmux drops a terminal's underline colour | `tmux set -as terminal-features ',<TERM>:usstyle'` |
| a terminal draws no pictures in place, or tmux holds no name for it | `tmux list-clients -F '#{client_termtype}'`, which names each terminal |

After a `terminal-features` line, attach to tmux again.

tmux can drop the pictures question view asks at launch. view waits up to 50 ms
for the terminal's first answers, then asks the question again 50, 200, 650 and
2000 ms after that wait ends while it stands unanswered. Pictures drawn as half
blocks turn to pixels when the answer comes. A terminal that draws no pictures,
a slow link to the terminal, or a window that is not shown leaves the question
unanswered, and the row says so. Once the four asks are spent, a focus gain or
a resize starts them over, up to four times in a session. Each ask is 78 bytes,
so a terminal that never answers is sent 1,638 bytes at most, the question at
launch included. While another program has the terminal, a video player for
one, view asks nothing, and the asks still owed are counted from the moment
view has the terminal back. On Windows view asks at launch only. Inside tmux,
`view doctor` waits up to 400 ms for the answers that come back through tmux
and asks again 50 and 200 ms in. It waits all 400 ms when an answer never
comes: under kitty 0.45, with `allow-passthrough off`, and inside tmux running
in tmux.

Inside tmux running in tmux, pictures and video show as half blocks.

tmux tells view its window was switched back to when tmux's `focus-events` is
`on`. view then reads a file changed elsewhere again, fires `FocusGained`, and
draws its pictures again, a picture opened while the window was hidden
included. Leaving the window fires `FocusLost`. Nothing else tells view the
window is shown again.

While `focus-events` is off the `tmux focus` row is a `note` that names
`tmux set -g focus-events on`. The row is there whether or not pictures draw.
A file changed elsewhere is not read again on your return, and `FocusGained`
and `FocusLost` never fire. Where pictures draw, a picture in an idle view
stays blank after the switch until view next writes to the screen, and under
`allow-passthrough on` a picture opened while the window is hidden never
draws.

A terminal attached later is read on view's next focus gain or resize, and
every second while pictures draw. It is sent the pictures that go out until
that read, which comes within about two seconds of the attach: the second
between reads, and up to 0.8 s more while tmux learns the new terminal's name.
The pictures are then deleted and show as half blocks.

## Features

One row per feature: `on` or `off` and the layer that decided it. The note
under the rows says how to give a feature back to your plugins. The line goes at
the top of `view.toml`, above any `[table]` line. Under `[native]` the same
setting reads `picker = false`:

```toml
native.picker = false

[ui]
panes = "tiles"
```

## AI

| Row | What it means | What to do |
|---|---|---|
| `[ai]` | the `[ai]` table could not be read, with the parser's reason | a `PROBLEM`: until the table is fixed, view uses the default agent |
| `agent` | the agent `[ai] agent` names, or `off` | a `PROBLEM` means this build has no agent by that name, or the program of the command `[ai] agent` gives is not on `PATH` |
| `adapter` | the adapter package the agent runs through, its pinned version, where view takes it from (`bundled with this install`, `already fetched` or `fetched on first use`) and whether its packages are `installed` | a `note` says view fetches it or installs its packages with npm the first time the agent panel opens. A `PROBLEM` names the tarball bundled with this install that fails its check (reinstall view from its release archive), or the variables none of which names a cache folder. See [ai.md](ai.md#where-the-adapter-comes-from) |
| `node` | where Node.js is, which the claude-code agent runs under | a `PROBLEM` means it is missing: install Node.js and put `node` on `PATH`, or turn the agent off with `[ai] enabled = false` |
| `npm` | where npm is, which installs the adapter's packages | a `PROBLEM` while the adapter is not installed yet. Once it is installed, view needs no npm |
| `protocol` | the version of the Agent Client Protocol view speaks | |

`view doctor ai` downloads and installs nothing, and starts no agent. An agent
given as a command line needs no `node` or `npm`, and the report leaves those
rows out for it. A command line prints as its program and the number of
arguments after it, such as `my-agent (and 2 arguments)`: an argument can be a
key or a token.

```text
AI
  ok       agent     claude-code  default
  note     adapter   claude-agent-acp 0.81.2, fetched on first use
           the first time the agent panel opens (<leader>ai or :View ai toggle),
           view downloads the adapter and installs its packages with npm
  ok       node      /home/linuxbrew/.linuxbrew/bin/node
  ok       npm       /home/linuxbrew/.linuxbrew/bin/npm
  ok       protocol  view speaks ACP version 1
```

## Media

| Row | What it means | What to do |
|---|---|---|
| `player` | the program `[media] player` names, found on `PATH` | a `note` when media plays in a tile, since only the full-screen player needs it. A `warn` when media plays full screen: audio and video do not play until you install mpv or name another player |
| `libmpv` | the library a video tile plays through, with the client API version it speaks | a `note` says it is missing and videos play full screen. A `warn` gives the reason it could not be opened, and videos play full screen |
| `plays in` | `a tile` or `the whole screen`, from `[media] mode` and libmpv | a `note` under `[media] mode = "pane"` without libmpv: install libmpv, or write `[media] mode = "auto"` |
| `video` | in a tile, `pixels` in a terminal that speaks the kitty graphics protocol and `half blocks` elsewhere. Full screen, `pixels` or `text cells` for mpv, and the video output view starts any other player with | |
| `sound` | the sound outputs the player tries, or `the player's own order` | a `note` says no PipeWire server is running and the player tries the listed outputs in order. If you hear nothing, name yours, such as `[media] audio_output = "pulse"` |

`[media] enabled = false` turns the section into one row, `off`.

## Browser

| Row | What it means | What to do |
|---|---|---|
| `browser` | the browser the browser tile starts, from `[browser] binary` or a search of `PATH` | the line under a `warn` or a `note` starts with what the tile itself shows. A browser view did not find comes with the line that names one, `[browser] binary = "/usr/bin/chromium"`, and every `warn` says that `[browser] enabled = false` turns the tile off |
| `page` | `pixels` or `half blocks`, how the tile draws the page in this terminal | |
| `profile` | `ephemeral` or `persistent`, from `[browser] profile` | |

## Remote

| Row | What it means | What to do |
|---|---|---|
| `ssh` | the ssh client a remote session runs, found on `PATH` | a `note` without `--remote`, a `PROBLEM` with it: install the OpenSSH client, which on Windows is the optional feature OpenSSH Client |
| `connection` | with `--remote`: whether the host answered | a `PROBLEM` names what went wrong, with the `ssh` line to run by hand. A `warn` means the host answered later than a session started with `view --remote` waits |

`view doctor --remote host` connects to the host the way a session does, with
the same `--ssh-port` and `--ssh-opt`, and asks the editor there for its
version. The section words work with it: `view doctor --remote host engine`
prints the editor on that host alone. Only the Engine and Remote sections
connect to the host.

With `--remote`, the Engine section describes the editor on the host. Its
`editor` row reads `nvim on host`, with `--nvim-bin` naming that editor, and its
`version` row compares the version with the one view is tested with, the way
the row does for this machine. The Media and AI sections say media and the
agent are off in a remote session. Config, Terminal, Features, Browser and
Variables describe this machine. The Try lines name the host.

A session logs in without a prompt, and so does the report, so ssh never waits
on a password or a host key. When ssh cannot connect or log in, the
`connection` row quotes the last line ssh wrote, lists the usual causes and
gives the `ssh` line to run by hand.

A session started with `view --remote` gives up after 5 seconds. One started
with `--detachable` or `--session` gives up after 15 seconds. The report waits
15 seconds, and a host that gives no answer by then is reported as silent. A
host that answers after 5 seconds is a `warn`.

Windows starts no detachable session, so there the report waits 5 seconds.

When the connection fails, the `editor` row is a `note` that points at the
Remote section, and the connection is the one problem. When the host answers
and its editor fails to run, the connection is `ok` and the `editor` row is the
problem. It names the exit status, or the signal that ended the editor, with
the line that runs the editor there by hand.

ssh runs the editor in a shell that does not read your shell profile, so an
`nvim` that only your profile puts on `PATH` is not found. Homebrew's on a Mac
is the common case, and `--nvim-bin /opt/homebrew/bin/nvim` names it.

The report prints nothing the far machine writes. It reads the version from
the editor's answer and says everything else in its own words. The one line it
quotes from ssh has every control and text-direction character taken out.

A host that answers. These are the Engine, AI, Media, Remote and Try sections of
the full report:

```text
Engine
  ok       editor   nvim on ada@mbp  PATH
  ok       version  v0.12.4, the version this release is tested with
  ok       layout   multigrid        default  predicted

AI
  ok       agent     off in a remote session: the files are on ada@mbp  predicted
  ok       protocol  view speaks ACP version 1

Media
  ok       media  off in a remote session: the files are on ada@mbp  predicted

Remote
  ok       ssh         ~/bin/ssh
  ok       connection  ada@mbp answered

Try
  view without your config:
    view --clean --remote ada@mbp
  if a window is drawn in the wrong place (docs/multigrid.md):
    view --single-grid --remote ada@mbp
```

A host ssh cannot log in to:

```text
view 0.0.1 doctor

Remote
  ok       ssh         ~/bin/ssh
  PROBLEM  connection  ssh could not connect to view-test-host
           ssh said "view-test-host: Permission denied (publickey)." ssh exits
           255 when it cannot connect, or cannot log in without asking a
           question. The usual causes, in the order they bite: no key the host
           accepts (no agent running, or no identity loaded into it), the host
           missing from known_hosts or presenting a changed key, a destination
           that does not resolve, or nothing listening on the port. Run it by
           hand, and it prints its own reason:
             ssh -T -o BatchMode=yes view-test-host true

0 warnings, 1 problem (Remote: connection)
```

A host with no editor by the name given:

```text
view 0.0.1 doctor

Engine
  PROBLEM  editor  nvim-not-here not found on ada@mbp  flag
           the editor you named is not there. ssh runs it in a shell that does
           not read your shell profile, so a PATH set there is not seen. Name
           the editor by its full path, as on a Mac with Homebrew:
             view doctor --remote ada@mbp --nvim-bin /opt/homebrew/bin/nvim
  ok       layout  multigrid                           default  predicted

0 warnings, 1 problem (Engine: editor)
```

## Variables

`view doctor variables` lists every variable view reads, with `not set` beside
the ones this run does not carry. The full report lists the variables that are
set and that your setup gave view. `PATH`, `HOME`, `USER`, `LOGNAME`,
`USERPROFILE`, `TERM` and `LANG` are set on every login, so the full report
lists them only when a `PROBLEM` row names one of them.

What a row prints:

| Variable | Row |
|---|---|
| `HOME` | the folder, written out whole |
| `PATH`, `LD_LIBRARY_PATH` | the folders it lists, with your home folder written `~` |
| `TERMINFO_DIRS` | the folders view searches for key names, split on `:` on every system, with your home folder written `~` |
| a single path, a word or a number | the value, with your home folder written `~` |
| a config key's variable | `set`. The key's row in the Config section shows the value |
| one that can hold a list, a command line, a web address or a password | `set` |
| one that only view's own tests and benchmarks read | listed when it is set, as a `note` |
| a `VIEW_` name nothing reads | `read by nothing`, as a `warn` in both reports, with the line that renames it to the nearest name view reads or unsets it |
| a value holding a control character | `set` |

The same rules hold in every section. A value from your config or your
environment that holds a control character prints as `set`. The `ai.agent` row
prints a command line as its program and the number of its arguments. The
`browser.home` row, and a notice that quotes an address, print the address
without a user, a password, a query or a fragment.

```text
Variables
  ok       XDG_CACHE_HOME   ~/.cache
  ok       XDG_CONFIG_HOME  ~/.config
           view doctor variables lists every variable view reads
```

## Try

Three commands, always printed with the whole report:

| Command | What it tells apart |
|---|---|
| `view --clean` | view without your config |
| the editor's own path | your config without view |
| `view --single-grid` | a window drawn in the wrong place (see [multigrid.md](multigrid.md)) |

A session's report adds `view doctor`, for the checks a session leaves to a
shell, and `view doctor terminal` inside tmux. In a remote session, and in a
report taken with `--remote`, each command names the host with `--remote` and
the editor's own path is left out. A `--nvim-bin` given on the command line
stays on each command. A remote session's report names `view doctor browser`
and `view doctor terminal` for the checks left on this machine.

## On Windows

The report prints paths and commands as Windows PowerShell 5.1 reads them.

| What | How it prints |
|---|---|
| a path under your home folder | with `~\` in front, such as `~\AppData\Local` |
| a path in a command | whole, such as `C:\Users\ada\nvim-win64\bin\nvim.exe --version` |
| a program whose path holds a space | quoted and run with `&`, such as `& 'C:\Program Files\Neovim\bin\nvim.exe' --version` |
| the line that removes a variable | `Remove-Item Env:VIEW_ENGINE_NVIM_BIN` |
| the editor's own line under a profile | `$env:NVIM_APPNAME = 'lazyvim'; C:\tools\nvim.exe; Remove-Item Env:NVIM_APPNAME` |
| the `ssh` line of a `--remote` report | the far command quoted for the far shell, then once more for PowerShell |
| the `browser` row | `not available on Windows`, with `[browser] enabled = false` under it |

The profile line sets `NVIM_APPNAME` for the PowerShell window, runs the
editor, and removes the variable when the editor quits. A value the window
already held for `NVIM_APPNAME` is removed with it.

## In a session

`:View doctor` opens the report for the session you are in, in a tab of its
own. It is laid out the way `view doctor` lays out its report in a shell, at 80
columns. Yank, search and scroll it with your own keys. `:q` closes the tab, and
the next `:View doctor` opens a fresh report. Asked again while the tab is open,
it moves to that tab and shows the report as the session stands now.

The session fills the report from what it has seen:

| Row | In a session |
|---|---|
| Config: a key a `:View` command changed | its value now, with `this session` beside it |
| Engine: editor and version | the editor attached to this session, and the version its handshake reported |
| Engine: layout | the layout the editor was attached with |
| Engine: host | the machine the editor runs on, in a remote session |
| Terminal | the answers the terminal gave this session, a late answer included |
| Features | each feature on or off, what view draws for it and the keys it took from your config |
| AI | whether the agent is on, each agent session, the protocol version its agent agreed and the edits that wait for review |

In a remote session the editor row names the host, and the profile row is left
out unless a flag, a variable or `view.toml` named a profile. The agent is off
in a remote session, and the AI section says so with the host.

These checks are left to `view doctor` in a shell: the player, libmpv and the
sound outputs, the browser, the agent's adapter, `node` and `npm`, an `nvim` on
`PATH` other than the one in use, and whether tmux passes a copy on.
`:View doctor config` and the other section words answer with the shell command
for that section.

On an 80x24 terminal with no config file:

```text
                         [No Name]   view://doctor 

 ╭ doctor ────────────────────────────────────────────────────────────────────╮
 │view 0.0.1 doctor                                                           │
 │                                                                            │
 │Config                                                                      │
 │  ok       file                   ~/.config/view/view.toml (not there)      │
 │  ok       keys.desktop_modifier  alt (no kitty keyboard protocol)  default │
 │           117 other keys are at their defaults: view doctor config lists   │
 │           them                                                             │
 │                                                                            │
 │Engine                                                                      │
 │  ok       editor   /home/linuxbrew/.linuxbrew/bin/nvim  PATH               │
 │  ok       version  v0.12.4, the version this release is tested with        │
 │  ok       profile  nvim (NVIM_APPNAME is unset)                            │
 │  ok       layout   multigrid                                               │
 │                                                                            │
 │Terminal                                                                    │
 │  ok       level               standard  probed                             │
 │  ok       sync                true                                         │
 │  ok       truecolor           true                                         │
 │  ok       kitty_kbd           false                                        │
 ╰────────────────────────────────────────────────────────────────────────────╯
```

## Sample

A run as a normal user in a terminal that answers none of the capability
questions, on a Linux machine with `nvim`, `node`, `npm` and `mpv` on `PATH`,
libmpv installed, no Chromium and no config file:

```text
view 0.0.1 doctor

Config
  ok       file                   ~/.config/view/view.toml (not there)
  ok       keys.desktop_modifier  alt (no kitty keyboard protocol)  default
           117 other keys are at their defaults: view doctor config lists them

Engine
  ok       editor   /home/linuxbrew/.linuxbrew/bin/nvim  PATH
  ok       version  v0.12.4, the version this release is tested with
  ok       profile  nvim (NVIM_APPNAME is unset)
  ok       layout   multigrid                            default  predicted

Terminal
  ok       level               basic  probed
  ok       sync                false
  ok       truecolor           false
  ok       kitty_kbd           false
  ok       unicode_boxes       true
  ok       kitty_graphics      false
  ok       picture_files       false
  note     pictures and video  half blocks
           a terminal that speaks the kitty graphics protocol shows pictures and
           video as pixels
  ok       cell size           not reported

Features
  ok       picker         on                     default  predicted
  ok       tree           on                     default  predicted
  ok       statusline     on                     default  predicted
  ok       notifications  on                     default  predicted
  ok       palette        on                     default  predicted
  ok       tabline        on (follows ui.panes)  default  predicted
           to give a feature back to your plugins, write native.<name> = false
           at the top of view.toml, above any [table] line. For example:
           native.picker = false

AI
  ok       agent     claude-code  default
  note     adapter   claude-agent-acp 0.81.2, fetched on first use
           the first time the agent panel opens (<leader>ai or :View ai toggle),
           view downloads the adapter and installs its packages with npm
  ok       node      /home/linuxbrew/.linuxbrew/bin/node
  ok       npm       /home/linuxbrew/.linuxbrew/bin/npm
  ok       protocol  view speaks ACP version 1

Media
  ok       player    /usr/bin/mpv                          default
  ok       libmpv    client API 2.5
  ok       plays in  a tile                                default  predicted
  ok       video     half blocks                                    predicted
  note     sound     pulse,alsa,oss,jack,sndio,sdl,openal  default
           no PipeWire server is running, so the player tries these outputs in
           order. If you hear nothing, name yours in view.toml:
             [media] audio_output = "pulse"

Browser
  warn     browser  not found  default
           no Chromium-family browser found (searched chromium,
           chromium-browser, google-chrome-stable, google-chrome, brave-browser,
           microsoft-edge-stable). Install chromium or set [browser] binary. If
           you do not use the browser tile, write [browser] enabled = false in
           view.toml. To name the browser view starts:
             [browser] binary = "/usr/bin/chromium"
  ok       profile  ephemeral  default

Remote
  ok       ssh  /usr/bin/ssh

Variables
  ok       XDG_CACHE_HOME   ~/.cache
  ok       XDG_CONFIG_HOME  ~/.config
           view doctor variables lists every variable view reads

Try
  view without your config:
    view --clean
  your config without view:
    /home/linuxbrew/.linuxbrew/bin/nvim
  if a window is drawn in the wrong place (docs/multigrid.md):
    view --single-grid

1 warning (Browser: browser), 0 problems
```

The same run with no terminal at all prints its Terminal section like this:

```text
Terminal
  note     level               basic               predicted
           this run has no terminal to ask. Run view doctor in the terminal you
           use
  ok       sync                false               predicted
  ok       truecolor           false               predicted
  ok       kitty_kbd           false               predicted
  ok       unicode_boxes       true          LANG  predicted
  ok       kitty_graphics      false               predicted
  ok       picture_files       false               predicted
  note     pictures and video  half blocks         predicted
           a terminal that speaks the kitty graphics protocol shows pictures and
           video as pixels
  ok       cell size           not reported        predicted
```
