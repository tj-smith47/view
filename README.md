<div align="center">

<img src="assets/view-logo.svg" width="120" alt="view logo">

# view

An agentic, Rust-fast terminal editor with a modern UI and Neovim mechanics.

[![CI](https://github.com/tj-smith47/view/actions/workflows/ci.yml/badge.svg)](https://github.com/tj-smith47/view/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/License-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![Status: pre-alpha](https://img.shields.io/badge/Status-pre--alpha-orange.svg)](#roadmap)

[Install](#install) &bull; [Features](#features) &bull;
[Performance](#performance) &bull; [Roadmap](#roadmap) &bull;
[Building](#building-from-source)

![view in Dracula with a file tree, a Rust file in its own frame, and an agent's proposed change under review beside the agent panel](assets/view-screenshot.png)

</div>

> [!WARNING]
> view is pre-alpha and not usable as a daily editor yet. Most of the visible
> feature set is still landing. See the [roadmap](#roadmap).

## What is view?

view is a terminal editor written in Rust with a modern, cohesive UI and
AI agents as a first-class part of the editor. One design system covers the
whole editor, the editor is on screen before your config has finished
loading, and an agent panel (`<leader>ai`) runs the coding agent you already
use, with in-editor review of every proposed change. view embeds Neovim as
its engine, so your existing config, plugins, LSP servers and treesitter
setup run unchanged. See [docs/ai.md](docs/ai.md).

## Features

**BYO Nvim config.** telescope, lualine, noice, nvim-cmp, treesitter,
mini.nvim and the rest load on day one. Where a plugin already draws
something view also draws, view draws it, and one config key hands it back.
Plugin messages show up in view's notifications, and everything holds up
over SSH and inside tmux.

**One design system.** The parts of the screen view draws (picker, file tree,
statusline, command palette, notifications, tabline) share one look, themed
live from your colorscheme. A single config key hands any one of them back
to the plugin you already use: copy [`view.toml.example`](view.toml.example)
to `~/.config/view/view.toml` and set `picker = false` under `[native]`.

**Every window is a frame.** Each window gets a frame of its own, with a
gap between them and your accent colour on the one you are working in. Turn
it off with one config key, or let view read your desktop and decide. See
[`docs/tiled-ui.md`](docs/tiled-ui.md).

![a Rust file beside the README, each in its own frame, stepped narrower and wider in resize mode, then fitted to its code](assets/tapes/tiled-panes.gif)

**Status in every frame.** Each window carries its own status along the
bottom of its frame: the mode in the window you are working in, and the
branch, diagnostics and cursor position in every window.

**Your tabs in the top row.** The row names what you have open, with the
host when you are editing remotely. Click a name to switch.

**The tree and the agent in windows of their own.** The file tree and the
agent panel can open beside your code as windows of their own, and your
buffers make room for them.

**Beside your code or floating over it.** The tree, the agent panel, the
palette, the notifications, the picture viewer, the player and the browser
each open as a window beside your code or float over it. One key moves all
seven between the two.

**Desktop keys where there is no desktop.** Over SSH or on a bare console,
view answers a tiling desktop's window keys: move between windows, zoom one,
open the tree or the palette. On a desktop that already owns those keys,
view keeps to leader keys. See [`docs/keymaps.md`](docs/keymaps.md).
Every key and command is on one page in
[`docs/cheatsheet.md`](docs/cheatsheet.md).

**See what a key just did.** `<leader>fk` opens a log of each mapping as it
fires: the key, whose mapping it is, and the mapping of yours it took the
key from.

![the key log listing mappings as they fire, one row showing the mapping of the user's own that a default took over](assets/tapes/key-log.gif)

**Agents in the editor.** A panel for the coding agent you already run, an
agent that sees the file, selection and diagnostics you are looking at, and
every proposed change reviewed as a diff in the file itself.

![the agent panel open beside a buffer, reviewing a proposed change](assets/tapes/agent-panel.gif)

**Several agents, one queue.** `<leader>an` starts another agent and
`<leader>aa` lists them, the one waiting on you first. Picking it puts you
on the file and line it is asking about. End one from the list with `x`.

**Remote editing.** `view --remote host:path` edits files on another
machine over SSH with the same editor, config and clipboard as at home. The
file tree, the file picker and live grep list and search that machine's
files, and the tree creates, renames and deletes there. What typing over a
link feels like is under [Performance](#performance).

![a sentence typed into a file on a remote host over SSH, each key showing as it is pressed](assets/tapes/remote-editing.gif)

**Leave a session running and come back to it.** Start with `view --detachable`,
step away by closing the terminal or with `:View session detach`, and
`view --connect` puts you back where you were, unsaved text included. It works
the same on another machine over SSH. See
[`docs/sessions.md`](docs/sessions.md).

**Your work survives a crash.** If the engine hangs or crashes underneath
view, it is interrupted or restarted with your buffers restored, and the
screen never goes blank. Unsaved changes come back when swap files are on,
as they are by default. See [`docs/recovery.md`](docs/recovery.md).

![a line typed and left unsaved, the hang banner, then the same buffer back after a restart with the typed line in it](assets/tapes/engine-restart.gif)

**Rewind the session.** Turn it on with `[dvr] enabled = true`, then
`<leader>fv` scrubs back through what the screen showed. Branch the editor
from any moment still in the recording, export a clip, and play it back.

![lines typed into a file, the scrub stepping back through them, then the editor branched from the earlier frame](assets/tapes/session-rewind.gif)

**Pictures in the editor.** Open a PNG, JPEG, GIF or WebP from the command
line, the tree or the picker, or rest on one in the tree to preview it. Sharp
on kitty, ghostty and other terminals that show pictures, blocky elsewhere.
Inside tmux they stay sharp once tmux lets pictures through, and
`view doctor` names the tmux line that does it.

![a picture opened beside a script, sharp in a tile of its own, then closed with q and the script as it was](assets/tapes/pictures.gif)

**Video and audio beside your code.** `view talk.mp4`, or a song or a video
picked in the tree or the picker, plays in a tile next to the file you are
editing. Sharp on kitty, ghostty and other terminals that show pictures, in
blocks elsewhere. `[media] mode = "handoff"` gives the player the whole
terminal. Install `mpv` with libmpv. view tells you when `mpv` is missing,
and without libmpv a video plays full screen.

![a video playing in a tile beside a script while a line is typed into the script](assets/tapes/videos.gif)

**A web page beside your code.** `:View browser open docs.rs` opens a page
in a tile you drive with vim keys: `j` and `k` scroll, `f` puts a short
label on every link and button so you click one by typing it, `i` types into
the page, `H` and `L` go back and forward, and a click lands where you
point. A page with a light and a dark look shows the one that matches your
theme. It runs a Chromium-family browser you already have, with a fresh
private profile each time unless you ask to keep one. See
[`docs/browser.md`](docs/browser.md).

**Fast where you feel it.** Launch, keypress and scroll are measured with
your config loaded. See [Performance](#performance).

**Everyday details.** Looks right in every terminal, from kitty and ghostty
down to 16 colors. The config is small: `[ui]` for the theme, `[engine]`
for your own nvim or `NVIM_APPNAME`, everything else optional, and
[`docs/config.md`](docs/config.md) lists every key with its default.

**Check your setup.** `view doctor` lists what view finds on this machine: your
config, the editor it runs and its version, what your terminal can show, which
parts of the screen view draws for you, your agent, your media player, your
browser and the environment variables view reads. Each problem comes with the
line that fixes it. `view doctor config` lists every setting with where it came
from, and `view doctor ai` checks your agent on its own. `:View doctor` shows
the report for the session you are in. `view doctor --remote host` checks
another machine before you open a session on it. See
[`docs/doctor.md`](docs/doctor.md).

## Performance

The numbers below were taken beside Neovim `v0.12.4` on a shared Linux dev
host. `dev-linux` is the default class of this page.

**You open a project.** You type `view ~/.config` and wait for the screen you
can start working in. Under a login-shaped plugin config (lazy.nvim, noice
and nvim-notify) that screen arrives in 54.3 ms under view against 51.9 ms
under Neovim: view 2.4 ms behind. The bar for this moment is level with
Neovim, so it is a bar view has not met. view's own tree, tabline and
status line are on screen in about 5 ms, drawn while your config is still
loading.

**You type.** You press a key and the character appears. Under that same
login-shaped config, view's worst keystroke in a thousand takes 1.46 ms
against Neovim's 1.20 ms, and at the median view is 20% behind against a bar
of 10%, a second bar missed by 10%. view can also draw the character it
expects before Neovim confirms it: under that same config the predicted
glyph is on screen in 0.35 ms at that same worst case, beside Neovim's
1.22 ms, and the glyph is corrected the moment Neovim answers. The
prediction is for editing over a network, which a separate acceptance leg
measures by adding network delay at four levels
(`scripts/acceptance/remote-rtt.sh`).

Scrolling, the picker, what happens when Neovim hangs, memory, and what
contributes to each of the numbers above:
[docs/performance.md](docs/performance.md). How they are measured:
[docs/benchmarking.md](docs/benchmarking.md).

## Roadmap

The goal is one terminal binary for anything you can view: a file, another
machine's tree, an image, a website, a video.

view brings together ideas from across the open-source community:

- [Omarchy](https://omarchy.org) and [Hyprland](https://hypr.land): tiling
  navigation, the window keys view answers over SSH, and one config that
  propagates everywhere
- [qutebrowser](https://qutebrowser.org): a browser driven by vim motions
- [tmux](https://github.com/tmux/tmux): sessions that outlive a connection
- [herdr](https://github.com/herdrdev/herdr): a fleet of agents as an
  attention queue
- Zed's [Agent Client Protocol](https://agentclientprotocol.com): the
  protocol an agent plugs into
- [kitty](https://sw.kovidgoyal.net/kitty/): the graphics and keyboard
  protocols
- [mpv](https://mpv.io): video playback

### Next

- **Windows.** A first-class Windows Terminal experience.

Beyond the feature list there is one standing direction: syntax
highlighting and LSP UI are drawn by view itself, one piece at a time.

## Install

Every release ships a bundle per platform: the `view` binary and the exact
Neovim the release was tested against, together in one archive. Nothing else
is needed on the machine. view ships with its own Neovim.

```bash
# pick your platform from https://github.com/tj-smith47/view/releases/latest
tar xzf view-v0.1.0-aarch64-apple-darwin.tar.gz
./view-v0.1.0-aarch64-apple-darwin/bin/view yourfile.rs
```

Move the whole extracted directory where you keep local software and put its
`bin/` on your `PATH`, keeping the directory intact:

```
view-v0.1.0-aarch64-apple-darwin/
├── bin/view
└── libexec/view/
    ├── nvim
    ├── share/nvim/runtime/
    └── adapters/
```

On Windows the archive is a `.zip` with the same shape (`bin\view.exe`,
`libexec\view\nvim.exe`).

### Verifying a download

Releases are signed with [cosign](https://docs.sigstore.dev) keylessly, and
the signing identity is the release workflow itself. Every archive ships a
`.sig` and a `.pem` beside it, and a `view_<version>_checksums.txt` covers
all of them.

```bash
cosign verify-blob \
  --certificate view-v0.1.0-aarch64-apple-darwin.tar.gz.pem \
  --signature view-v0.1.0-aarch64-apple-darwin.tar.gz.sig \
  --certificate-identity "https://github.com/tj-smith47/view/.github/workflows/release.yml@refs/tags/v0.1.0" \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  view-v0.1.0-aarch64-apple-darwin.tar.gz
```

```bash
sha256sum --check --ignore-missing view_0.1.0_checksums.txt
```

## Building from source

You will need stable Rust, [Task](https://taskfile.dev), and the Neovim version
`.engine-pin` names on your `PATH`. A source build resolves `nvim` from your
`PATH`.

```bash
git clone https://github.com/tj-smith47/view.git
cd view
task build
target/release/view yourfile.rs
```

Best experience on kitty, ghostty, or WezTerm; view degrades gracefully on
less capable terminals.

To record what view does in a session, see
[docs/debugging.md](docs/debugging.md).

## License

MIT or Apache-2.0, at your option.
