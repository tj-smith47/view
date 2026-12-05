# view doctor

`view doctor` lists what view finds on this machine: the config it reads, the
editor it runs, what the terminal can show and which of view's own features are
on. Each row that needs attention carries the line that fixes it.

```sh
view doctor
view doctor config
view doctor engine --nvim-bin /opt/nvim/bin/nvim
view doctor --clean
```

The word `doctor` comes first. view's own flags follow it, before or after the
section word, and change the report the way they change a session: `--config`
names the file it reads, `--clean` reads no config at all, `--nvim-bin` names
the editor, `--tier` names the terminal's level. The report starts no session,
and the editor it asks for a version reads no config.

The flags that reach another machine, another session or another report do not
combine with `doctor`: `--remote`, `--connect`, `--list`, `--kill`,
`--ssh-port`, `--ssh-opt`, `--print-caps` and `--print-clipboard`. Each is
refused with status 2.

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

With no word, the report prints all four and then the Try lines. Any other word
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

| Status | When |
|---|---|
| `0` | no row is a problem |
| `1` | a row is a problem |
| `2` | the command line is wrong |

## Config

| Row | What it means | What to do |
|---|---|---|
| `file` | the `view.toml` this run reads, `(not there)` when there is none, or `none` under `--clean` | a `PROBLEM` names the line and column the file cannot be read at, and view ignores the whole file until that line is fixed |
| a key | a key a flag, a `VIEW_*` variable or the file set, with that layer after it | |
| `keys.desktop_modifier` | the modifier the desktop keys use, decided by the terminal's keyboard support | |
| `notice` | a value view set aside this run, in its own words | change or remove the setting it names |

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

The terminal is asked whenever the run has one, also when the report itself goes
to a pipe or a file. A run with no terminal at all, such as a CI job or an ssh
command without one, reads every row from the environment and marks it
`predicted`. A capability a variable decided names that variable.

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

## Try

Three commands, always printed with the whole report:

| Command | What it tells apart |
|---|---|
| `view --clean` | view without your config |
| the editor's own path | your config without view |
| `view --single-grid` | a window drawn in the wrong place (see [multigrid.md](multigrid.md)) |

## Sample

A run in a terminal that answers none of the capability questions, on a Linux
machine with `nvim` on `PATH` and no config file:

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

Try
  view without your config:
    view --clean
  your config without view:
    /home/linuxbrew/.linuxbrew/bin/nvim
  if a window is drawn in the wrong place (docs/multigrid.md):
    view --single-grid

0 warnings, 0 problems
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
