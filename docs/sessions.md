# Sessions

A session is an editor that keeps running when view closes. You can leave it,
close the terminal or lose the connection, and come back to it later with
every buffer and its unsaved text where you left it.

## Start, step away, come back

Start view as a session:

```console
$ cd ~/notes
$ view --detachable
```

The session is named after the directory you started in, here `notes`. Give
it a name of your own with `--session`:

```console
$ view --session work
```

Step away with `:View session detach`, or nvim's own `:detach`. view closes,
the editor keeps running, and the terminal shows how to come back:

```
view: detached from session 'notes'; reattach with view --connect notes
```

Closing the terminal window leaves the session running too. That holds while
view shows an editor `:connect` reached from the session.

Come back to it:

```console
$ view --connect notes
```

The screen comes back with the unsaved text on it. With one session running,
`view --connect` on its own reaches it.

`--connect` also takes the path of any nvim listening on a socket:

```console
$ view --connect /tmp/nvim.sock
```

Leaving that editor prints the same note with the path in it:

```
view: detached from /tmp/nvim.sock; reattach with view --connect /tmp/nvim.sock
```

If the editor of a session you started dies, view starts it again under the
same name.

## See what is running

```console
$ view --list
  notes            pid 41233  ~/notes   1 unsaved    detached
  work             pid 41510  /src      12 unsaved   attached (3)
  wedged-session   pid 7      not answering
  lost             pid ?      not answering
```

| column | what it shows |
| --- | --- |
| first | the session's name |
| `pid` | the editor's process id, `?` when the session has no pid file |
| directory | where the editor is working, with your home written `~` |
| `unsaved` | the buffers `:qa` would refuse to quit over |
| last | `detached`, or how many views are attached |

A session whose editor gives no answer within a second is listed as
`not answering`. With no session running, `--list` prints nothing.

## Stop a session

```console
$ view --kill notes
view: session 'notes' has unsaved changes: notes.md. Use --force to discard them
$ view --kill notes --force
$
```

`--kill` asks the editor to quit and prints nothing once it has stopped. It
sends no signal. An editor still running a second after it was asked keeps
running, and `--kill` says so. `--force` discards the unsaved changes, asks
the editor to quit, and kills it if it is still running 2.5 seconds later.
view kills a process only while it is still the one serving that session.

## Two views on one session

Run `view --connect notes` in a second terminal while the first is still
attached. Both show the same buffers.

- `view --list` shows `attached (2)`.
- A view key or a `:View` command acts in the view you typed it in.
- `:View session detach` in one view closes that view. The other keeps the
  session.
- A quit typed in either view ends the session, and both views exit with
  status 0.
- The screen takes the size of the smaller terminal.
- A paste from the system clipboard reads the clipboard of the view that
  attached last.

## Sessions on another machine

A session can run on another machine over ssh. The editor runs there, and it
keeps running when view detaches or the connection drops.

```console
$ view --remote devbox:~/src --session work
view: starting session on devbox
```

| command | what it does |
| --- | --- |
| `view --remote devbox:~/src --session work` | starts the session `work` on devbox |
| `view --remote devbox:~/src --detachable` | starts a session named after the directory on devbox, here `src` |
| `view --connect devbox:work` | comes back to it |
| `view --connect devbox:` | comes back to the only session on devbox |
| `view --list devbox` | lists the sessions on devbox, with the same columns, `~` being your home there |
| `view --kill devbox:work` | stops one, with the same refusals and the same `--force` |

Without `--session`, the name comes from the path after the host: the
directory it names, the directory holding it when it names a file, or your
home there when no path is given.

The file tree and the file picker list that same directory, and stay on it
after a `:cd`. `view --connect devbox:work` lists the directory the session
was started on.

An IPv6 host is written in brackets: `view --connect [::1]:work`.

Check a machine before you open a session on it:

```console
$ view doctor --remote devbox
```

The report connects the way a session does, with the same `--ssh-port` and
`--ssh-opt`, and says whether devbox answered and which editor runs there, with
the line that fixes what it finds. See [doctor.md](doctor.md#remote).

`--ssh-port` and `--ssh-opt` work beside each of these commands. The note view
prints when you detach repeats them, so the command it gives you reaches the
session again:

```console
$ view --remote devbox:~/src --session work --ssh-port 2222
```

```
view: detached from session 'devbox:work'; reattach with view --connect devbox:work --ssh-port 2222
```

An `--ssh-opt` value with a space in it is repeated quoted
(`--ssh-opt 'ProxyJump bastion'`), and `--nvim-bin` is repeated as well when
you gave one.

Coming back prints one line first, while view finds the session:

```console
$ view --connect devbox:work --ssh-port 2222
view: reaching devbox
```

When the ssh connection drops, view connects again to the same editor on
devbox, with the unsaved text intact. A connection that dies without a word is
noticed in about 15 seconds. A `ServerAliveInterval` or `ServerAliveCountMax`
you pass with `--ssh-opt` is used in place of view's own.

## Commands inside a session

| typed in a session | what happens |
| --- | --- |
| `:View session detach` | view closes and the editor keeps running. The terminal shows the command that comes back. |
| `:detach` | the same as `:View session detach` |
| `:restart` | the editor restarts and view shows the restarted one, still under the session's name. `--list` and `--kill` reach it. The tree, the agent panel, the message history, the picture viewer, the player and the browser open again in it where each had a window of its own. |
| `:connect PATH` | this view moves to the editor at `PATH`. A notice says the session keeps running, and `:detach` there brings you back to it. The player and the browser come along, still playing and on the same page. |
| `:q` or `:qa!` in the editor `:connect` reached | that editor quits and view goes back to the session. The same happens when that editor dies. |
| `:cq 3` in the editor `:connect` reached | that editor quits and view exits with status 3. The session keeps running, and the terminal shows the command that comes back. |
| `:connect! PATH` | the session's editor quits as nvim's `:connect!` makes it, and its unsaved text goes with it. A notice names the files. The session has ended, and a quit in the editor at `PATH` ends view. |
| `:q`, `:qa` | the editor quits and the session ends. Every view attached exits with status 0. |
| `:cq 3` | the session ends, and view exits with status 3 |

In a view started without a session, `:View session detach` says the first
line below, and `:detach` leaves view attached and says the second:

```
This session is not detachable. Start it with view --detachable.
This session is not detachable, so it stayed attached. Start it with view --detachable.
```

The player and the browser stay open, still playing and on the same page.

In a `--remote` session that is not detachable, `:detach` and `:connect`
restart the editor, and a notice says so:

```
This session is not detachable, so it restarted the editor. Start it with view --detachable.
The command :connect reaches a socket on this host, and this session runs on another, so it restarted the editor.
```

What you type after `:restart`, `:connect PATH` or `:detach` goes to the
editor that comes up in its place, in the order you typed it. Where a session
on this machine cannot detach, `:detach` keeps the same editor, and what you
typed goes to it. `:restart<CR>ihello<Esc>` typed in one go writes `hello` in
the restarted editor. The same holds for `<F5>` pressed at the banner that
says the editor stopped answering or closed. Pressing `<F5>` again while that
restart is under way does nothing. When an editor restarts from a mapping or
after a crash and keys typed just before it went to the editor that closed,
view drops the keys typed after them and a notice says how many it dropped.
View drops them with a notice as well when the editor closed and none came up
in its place within ten seconds.

When the restarted editor does not answer at once, view makes up to five
attempts, waiting longer between them, and a notice counts the attempts:

```
The restarted editor does not answer yet. Reconnecting (2/5).
```

What you type meanwhile waits for the restarted editor. When the last
attempt fails, view exits with status 1. If the restarted editor is still
running, the terminal shows the command that reaches it:

```
view: the restarted editor is still running; reattach with view --connect devbox:work
```

`view --connect work`, `view --session work`, or
`view --remote devbox --session work` for a session on another machine,
reaches the same editor. `--list` shows it.

A restarted editor on another machine that no session name reaches is
stopped before it has opened a file. When view cannot reach the machine to
stop it, the terminal shows where it may still wait.

In a session on another machine, `:connect PATH` is refused, because the path
names a socket on this machine:

```
:connect reaches a socket on this host, and this session runs on another, so it stayed attached.
```

## Where sessions are kept

Each session is a socket and a pid file in `~/.local/state/view/sessions`, or
`$XDG_STATE_HOME/view/sessions` when that is set. A session on another machine
is kept in the same place there.

```
~/.local/state/view/sessions/
├── notes.sock
├── notes.pid
├── work.sock
└── work.pid
```

The `sessions` directory is made readable by you alone (mode `0700`). view
refuses the state directory, the `view` directory in it and `sessions` when
one of them is a link, belongs to another user or is open to other users. A
socket nothing answers on is cleaned up the next time view looks.

## Names

A session name holds letters, digits, `.`, `_` and `-`, and does not start
with `-`.

| how you start it | the name |
| --- | --- |
| `view --session work` | `work` |
| `view --detachable` in `~/src/my notes!` | `mynotes`, the directory's name with every other character taken out |
| `view --detachable` in `~/src/--notes` | `notes`, the directory's name without the `-` it starts with |
| `view --detachable` in a directory whose name keeps none of them | `session` |
| a second `view --session work` while `work` runs | `work-2`, then `work-3` and on |

The name of a session whose editor has died is free again.

## Every launch a session

To make every launch a session, set the key in `~/.config/view/view.toml`:

```toml
[engine]
detachable = true
```

or the environment variable, which takes `true`, `false`, `1` or `0`:

```console
$ export VIEW_ENGINE_DETACHABLE=1
```

`--detachable` and `--session` come first, then the variable, then the file.
This covers launches with `--remote` as well.

## Exit codes and refusals

Status 2 means the command line is wrong, and 1 means view refused to run it.

| exit | when |
| --- | --- |
| `0` | a detach, a quit, a `--list`, a `--kill` that stopped the session |
| `1` | a refusal from the list below, or a restarted editor view could not reach |
| `2` | a wrong command line, such as `--ssh-port` or `--ssh-opt` with no host named, or `--clean` with `--config` |
| other | the status a `:cq` named |

Each refusal starts with one line naming the problem.

| line | what to do |
| --- | --- |
| `view: no sessions are running. Start one with view --detachable` | start one with `view --detachable` |
| `view: 2 sessions are running; name one:` followed by the `--list` table | run `view --connect NAME` with a name from the table |
| `view: no session 'notes' is running` | check the name with `view --list`. A leftover socket and pid file for that name are removed. |
| `view: no session 'notes.md' is running, and notes.md is a file here. Open it with view notes.md` | open the file with `view notes.md` |
| `view: on devbox: 2 sessions are running; name one:` followed by the table | run `view --connect devbox:NAME` with a name from the table |
| `view: no session 'devbox:work' is running` | check the name with `view --list devbox` |
| `view: no editor listens on /tmp/nvim.sock` | check the path, or start that editor with `nvim --listen /tmp/nvim.sock` |
| `view: session 'notes' does not answer` | the editor is stuck. Stop it with `view --kill notes --force`. |
| `view: session 'notes' has unsaved changes: notes.md. Use --force to discard them` | attach and save, or pass `--force` to throw the changes away |
| `view: session 'notes' is still running. Use --force to kill it` | the editor did not quit when asked. Pass `--force`. |
| `view: session 'notes' does not answer. Use --force to kill it` | pass `--force` |
| `view: session 'notes': its server refused to quit: E37: ...` | the editor gave the error shown. Attach and deal with it, or pass `--force`. |
| `view: session 'notes' does not answer and has no pid file to kill it by` | find the process yourself with `ps` and end it |
| `view: session 'devbox:work' does not answer, and devbox cannot confirm which process serves it, so nothing was killed` | log in to devbox and end the process yourself |
| `view: devbox has no nvim to run` | install nvim on devbox, or name it with `--nvim-bin` |
| `view: ":work" is no session: give a session name, a socket path, HOST:NAME, or HOST: for the only session on HOST` | write the host, as in `devbox:work` |
| `view: "a b" is not a session name: use letters, digits, '.', '_' and '-', with no '-' first` | pick a name from those characters that does not start with `-` |
| `error: --remote devbox;x names a destination ssh refuses: ssh takes no ';' in a host name on its command line. ...` | write the host as ssh knows it, or name it in `~/.ssh/config` and pass that name |
| `error: --ssh-port and --ssh-opt need a host: --remote HOST, --connect HOST:NAME, --list HOST or --kill HOST:NAME` | add the host, as in `view --list devbox --ssh-port 2222` |
| `view: detachable sessions arrive with Windows support` | run sessions on Linux or macOS. On Windows, start view without session flags. |

A refusal about the sessions directory names the directory and what is wrong
with it: that it is a link, belongs to another user or is open to other users,
that its path holds a `:`, or that the socket path in it is too long. Fix the
permissions with `chmod 700` on the directory it names, or set
`XDG_STATE_HOME` to a shorter path with no `:` in it.

## Limits

- Windows runs no sessions yet.
- A machine whose login manager ends a user's processes at logout
  (`KillUserProcesses=yes` in systemd-logind) ends a detached editor when your
  last login there ends.
- A home directory on a filesystem that cannot hold Unix sockets cannot hold
  sessions. Set `XDG_STATE_HOME` to a directory on a local disk.
- On another machine, a login shell of csh or tcsh cannot run view's launch,
  as with any `--remote` launch, and fish changes a value holding a backslash.
- A forced stop of an editor that does not answer on another machine works
  when that machine runs Linux or macOS. Anywhere else view cannot confirm
  which process serves the session, and kills nothing.
- A session started on a machine itself and one started there over ssh at
  the same moment under the same name end in a refusal for one of them.
