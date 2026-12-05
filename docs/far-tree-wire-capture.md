# Capture: the file tree of a remote session on a real host

Captured live on 2026-12-04. view ran on Linux (OpenSSH 10.2 client) and
started the editor on a Mac (macOS 27.3, OpenSSH 10.5 server, nvim 0.12.6)
with `view --clean --remote mbp:<path> --nvim-bin /opt/homebrew/bin/nvim`.
Source of truth for which folder the tree lists for each shape of `<path>`,
and for what the far side answers when the path is absent. The tree's side is
`crates/view-core/src/update/tree_far.rs`.

## Capture method

Each run started a fresh session in a 110x30 tmux pane, typed
`:View tree focus`, and recorded the screen with `tmux capture-pane`. The
samples keep the tree's title row and its first rows. The Mac user's home is
written `/Users/<user>`. Nothing else is changed.

## A non-login ssh shell does not find a Homebrew nvim

The far editor is started by a non-login shell, whose `PATH` on macOS has no
`/opt/homebrew/bin`. Without `--nvim-bin` view stops before the first screen
and says:

```
view: the ssh client reached mbp and authenticated, and a plain command ran
there and succeeded, so the connection is not what failed. The remote editor
is: `nvim` either did not start on that host, or started and did not speak
the msgpack-RPC an embedded editor speaks. Check it on the far side with
`ssh mbp 'nvim --version'`, and name a different one with --nvim-bin, which
points at the remote editor for a --remote session.
```

## A path that names a file lists the folder holding it

`--remote mbp:repos/view/Cargo.toml`. The path is relative to the login
folder. The tree is rooted at `/Users/<user>/repos/view`, and the rows carry
the far repository's git marks.

```
  mbp                                        repos/view/Cargo.toml
 ╭ mbp:/Users/<user>/repos/v… ╮ ╭ Cargo.toml ────────────────────────
 │ >   ✗ ★ .claude           │ │[workspace]
 │     .git                  │ │resolver = "2"
 │     ✗ .github             │ │members = [
 │     ✗ ★ assets            │ │    "crates/view",
```

## The root stays where the session started after a `:cd`

The same session with `:cd ~/repos/view/crates` typed before the tree first
opened. The tree lists the same folder.

```
  mbp                                       ~/repos/view/Cargo.toml
 ╭ mbp:/Users/<user>/repos/v… ╮ ╭ Cargo.toml ────────────────────────
 │ >   ✗ ★ .claude           │ │[workspace]
 │     .git                  │ │resolver = "2"
```

Before commit `81f25bf8` this run showed an empty tree titled
`mbp:/Users/<user>/repos/view/repos…`: the relative path was joined onto the
folder the `:cd` had moved to.

## A path that names a new file lists its folder

`--remote mbp:repos/view/docs/not-yet.md`, where `docs` exists and the file
does not. The buffer is empty and the tree lists `docs`.

```
 ╭ mbp:/Users/<user>/repos/v… ╮ ╭ not-yet.md ────────────────────────
 │ >    ✗ acp-fs-wire-capture │ │
 │      ✗ acp-v1-wire-capture │ │~
```

## A path whose folder is absent says so

`--remote mbp:repos/view/no-such-folder/x.md`. The tree has no rows, and its
last row carries the line `Not found: <host>:<path>`. The words come first,
since the tree at its default width cuts the line inside the path.

```
 ╭ mbp:/Users/<user>/repos/v… ╮ ╭ x.md ──────────────────────────────
 │                             │ │
 ⋮
 │   Not found: mbp:/Users/<u │ │~
 ╰─────────────────────────────╯ ╰ 1:1 ───────────────────────────────
```

## The tree moves with the vim keys

In the session opened on `Cargo.toml`, `j` twice put the selection on the
third row, `G` on the last row, and `gg` back on the first.

```
 │     ✗ ★ .claude           │ │[workspace]
 │     .git                  │ │resolver = "2"
 │ >   ✗ .github             │ │members = [
```

## A path under `~` names the home folder

`--remote 'mbp:~/repos/view/crates'` lists `/Users/<user>/repos/view/crates`.

```
 ╭ mbp:/Users/<user>/repos/v… ╮ ╭ crates ────────────────────────────
 │ >   ✗ ★ view              │ │" ==================================
 │     ✗  ★ view-ai         │ │" Netrw Directory Listing
```

## A config on the far host keeps its own tree key

With the far host's own config loaded (no `--clean`), `<Space>e` opened that
config's tree plugin, since the mapping belongs to the config.
`:View tree focus` opened view's tree.
