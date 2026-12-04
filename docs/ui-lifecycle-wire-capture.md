# Wire capture: the UI lifecycle of the pinned engine

What the pinned engine sends and does when a UI's session ends without a quit
(`:detach`, `:connect`, `:connect!`, `:restart`), where an `--embed` child
listens, how a `--listen` server behaves while `--cmd` runs, and what happens
to a far server when the ssh channel closes.

Every fence below is the output of
`crates/view-oracle/tests/lifecycle_capture.rs`, which re-runs the capture and
fails when a fence and the live engine part. Each run leaves its transcripts
under `target/lifecycle-capture/`.

## Engine identity

```
$ nvim --version | head -3
NVIM v0.12.4
Build type: Release
LuaJIT 2.1.1787058514
```

Matches `.engine-pin` (`v0.12.4`). The test compares both.

## Capture method

Each UI is a real `nvim --embed --clean` child with the environment of
`EngineConfig::isolated`, attached at 80x24 with `UI_EXT_OPTIONS` over a bare
`EngineHandle::start` connection. The `connect` and `restart` tuples are read
from the raw `redraw` params there, before any decoding.

- The runtime directory (`XDG_RUNTIME_DIR`) and every socket sit in a scratch
  directory the test removes.
- Every UI child gets a `VimLeavePre` hook, passed as a `--cmd`. It writes a
  marker file, writes the pids of the server's children to a file of their
  own, and sends view's `view_leaving` request on the stdio channel, which
  the connection answers and records.
- After the command, the capture lists every notification up to `EOF`. The
  screen updates every redraw carries are left out: `grid_*`, `hl_*`,
  `default_colors_set`, `option_set`, `mode_*`, `chdir`, `win_viewport` and
  `flush`.
- A fresh client then connects to the old server's socket and reads
  `v:servername`, the number of attached UIs, and the pid.

Placeholders:

| Placeholder | Stands for |
| --- | --- |
| `<SOCK>` | the socket the server was started on with `--listen` |
| `<TARGET>` | the socket of the server `:connect` names |
| `<RUNTIME>` | the scratch runtime directory |
| `<PID>` | the server's pid |
| `<LEAVE_HOOK>` | the `VimLeavePre` hook's `--cmd` text |
| `<PID_NOTE>` | a `--cmd` given to every server: one whose parent is not the test writes its pid to a file, and the test kills it by that pid when it ends, once its command line shows it is still an nvim |

## Session ends

### `:detach` on an `--embed` UI

```
:detach -> channel closed
redraw error_exit [0]
EOF
VimLeavePre: not fired
child: running
connect: accepted
v:servername: <SOCK>
nvim_list_uis(): 0
after the probe, VimLeavePre: not fired
```

The engine sends `["error_exit", 0]` and then closes the channel. `VimLeavePre`
does not fire. The child keeps running and answers on its socket with no UI
attached.

### `:connect {addr}`

```
:connect <TARGET> -> channel closed
redraw connect ["<TARGET>"]
redraw error_exit [0]
EOF
old server: running
VimLeavePre: not fired
connect: accepted
v:servername: <SOCK>
nvim_list_uis(): 0
```

The payload is the address exactly as typed. `error_exit` with code 0 follows
it, and then the channel closes. The old server keeps running, as after
`:detach`.

### `:connect! {addr}`

```
:connect! <TARGET> -> channel closed
redraw connect ["<TARGET>"]
redraw error_exit [0]
EOF
old server: exited
VimLeavePre: fired
```

The same two events. `VimLeavePre` fires and the old server exits.

### `:connect! {addr}` with a modified buffer

```
swap files before: 1
&modified before: 1
line 1 before: "changed"
:connect! <TARGET> -> channel closed
redraw connect ["<TARGET>"]
redraw error_exit [0]
EOF
old server: exited
VimLeavePre: fired
swap files after: 0
file on disk: "kept\n"
```

This UI has swap files on and has changed line 1 of a named file. The old
server exits with the change unsaved. It deletes its swap file, and the file on
disk still holds its old text. The unsaved change is gone.

### `:restart`

```
old v:argv: nvim | --listen | <SOCK> | --cmd | <PID_NOTE> | --embed | --clean | -n | --cmd | set updatecount=0 | --cmd | <LEAVE_HOOK> | --cmd | let g:view_cmd_ran = 1
:restart -> channel closed
redraw restart ["<SOCK>"]
EOF
recorded leave: Restarting { listen: "<SOCK>" }
old server: exited
VimLeavePre: fired
restarted v:argv: nvim | --embed | --listen | <SOCK> | --cmd | <PID_NOTE> | --clean | -n | --cmd | set updatecount=0 | --cmd | <LEAVE_HOOK> | --cmd | let g:view_cmd_ran = 1
restarted v:servername: <SOCK>
restarted nvim_list_uis(): 0
restarted v:vim_did_enter: 0
restarted exists('g:view_cmd_ran'): 0
restarted VimLeavePre autocmds: 0
restarted pid is a child of the old server at VimLeavePre: true
restarted pid wrote <PID_NOTE>'s file: false
restarted pid is the old server's: false
restarted parent is the old server: false
restarted parent is the process that spawned the UI: false
```

- `["restart", listen_addr]` and the request `VimLeavePre` sends both arrive
  before `EOF`. The connection records the leave as a restart to that
  address.
- `listen_addr` is the old server's own `--listen` path.
- The new server is a new process. Its `v:argv` holds every argument of the
  old one, `--embed` and `--listen` included, with `--embed` moved to the
  front. It serves that same socket with no UI attached.
- In the runs taken for this page, one connect made at `EOF` with no retry was
  accepted and answered by a process other than the old server. The test
  writes that line to `target/lifecycle-capture/restart-first-connect.txt` and
  compares it with nothing.
- The new server waits for a UI before it finishes startup. `v:vim_did_enter`
  reads 0, `g:view_cmd_ran` is unset and no `VimLeavePre` autocmd exists, and
  each of the last two is set by a `--cmd`. None of its `--cmd`s has run.
- The new server is a child of the old one when `VimLeavePre` fires. Once the
  old one exits, its parent is neither the old server nor the process that
  spawned the UI.

## Where a server listens

### `v:servername` of an `--embed` child

```
without --listen: v:servername: <RUNTIME>/nvim.<PID>.0
without --listen: connect: accepted
without --listen: v:servername: <RUNTIME>/nvim.<PID>.0
without --listen: nvim_list_uis(): 1
with --listen: v:servername: <SOCK>
with --listen: connect: accepted
with --listen: v:servername: <SOCK>
with --listen: nvim_list_uis(): 1
```

An `--embed` child with no `--listen` listens on `nvim.<pid>.0` in the runtime
directory. With `--listen` it listens on the path given, and that is
`v:servername`. Both accept a second client while the UI stays attached.

## A server before startup finishes

Both runs start `nvim --listen <SOCK> --headless --clean -n` with one `--cmd`
that runs Lua, stdio on `/dev/null`.

### A `--listen` server is bound before `--cmd` runs

```
connect: accepted
v:servername: <SOCK>
nvim_list_uis(): 0
socket at --cmd: socket
v:vim_did_enter at --cmd: 0
server: exited on qa!
```

The `--cmd` stats `v:servername` and finds a socket there, while
`v:vim_did_enter` is still 0.

### `vim.wait` in `--cmd` serves socket requests

```
connect during --cmd: accepted
nvim_eval('v:vim_did_enter'): 0
nvim_command('let g:view_go = 1'): ok
after the wait, v:vim_did_enter: 1
vim.wait returned: true
server: exited on qa!
```

The `--cmd` is `vim.wait` until `g:view_go` is set. A client on the socket gets
answers during that wait: `v:vim_did_enter` reads 0, and its `let g:view_go = 1`
ends the wait. Startup then finishes.

## Remote

### A remote server after the ssh channel closes

```
--embed, stdio is the channel: accepting before the drop: true
--embed, stdio is the channel: after the drop: exited
--embed, stdio is the channel: socket file left: false
--headless, stdio on /dev/null, backgrounded: ssh client: exited
--headless, stdio on /dev/null, backgrounded: connect: accepted
--headless, stdio on /dev/null, backgrounded: v:servername: <SOCK>
--headless, stdio on /dev/null, backgrounded: nvim_list_uis(): 0
```

The client is `scripts/test-fixtures/fake-ssh`, run as
`ssh -T stub-host <command>`. It runs the command on this host through `sh -c`,
the way a remote shell does. It has no sshd, so a hangup sshd would send is
outside this run.

| Far command | When the channel closes |
| --- | --- |
| `nvim --embed --clean -n --listen <SOCK>` on the client's stdio | the server exits and removes its socket |
| `nvim --headless --clean -n --cmd '<PID_NOTE>' --listen <SOCK> </dev/null >/dev/null 2>&1 &` | the client exits, and the server keeps serving `<SOCK>` |
