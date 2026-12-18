# AI agents

`<leader>ai` (or `:View ai toggle`) opens the AI panel and, on its first use
per project, asks you to trust the project root before any agent starts:

```
Trust /home/you/project to launch an AI agent? Agents can read and write
files in this project.
```

Press `y` to trust it. `No` is the default, so `<CR>` or `<Esc>` declines.

Trust is per-project and durable. Answer once, and every later session in
the same root skips the prompt. An agent's file reads and writes are
confined to that root for as long as the session runs.

## The panel

The panel's title is the agent's name, as the agent gives it when the
session starts. Until then it is the name your config gives the agent. While
you are in the panel the title also names the way out:

```
╭ Claude Code: Esc returns ─────╮
```

A windowed panel's tile is titled `Agent: Claude Code`.

The panel is a transcript. Your prompts, the agent's replies, and the
agent's reasoning each speak in their own voice. Each entry opens with its
own marker and paints in its own color from your colorscheme, and
reasoning keeps an entry of its own:

```
❯ summarize the retry policy
● The client retries five times with a fixed 200ms delay.
◦ checking whether the cap is configurable
```

A prompt appears the moment you send it. The header's first row keeps the
session's accounting as the agent reports it:

```
context 8153/200000, cost 0.14 USD
```

Tool calls appear as they start and update in place as they finish, and
their marker says where each one stands: `·` waiting, a spinner while it
runs, `✓` done, `✗` failed:

```
✓ Read src/client.rs
⠹ Run tests
```

A call the agent never finished, which is what a session that crashes
mid-call leaves behind, settles back to `·`.

The agent's plan reads the same way, one row per task: `·` not started,
`▸` under way, `✓` done.

The panel is non-modal: `<Esc>` steps out of the composer and leaves the
panel on screen beside your buffer, and while you are out of it every key
reaches the editor exactly as it did before. When the panel is open but not
focused it says so and names the way in (`:View ai focus`). `<leader>ai`
reads the panel and its placement before it acts:

| the panel is | `<leader>ai` |
| --- | --- |
| closed | opens it and puts the cursor in the composer |
| open, and you are in it | closes it |
| floating, and you are not in it | puts you back in it |
| in a window of its own, and you are not in it | closes it |

nvim's window keys reach a panel in a window of its own as well.

Closing it, whichever way you get there, leaves the agent session running,
and reopening it brings the transcript back where you left it.

The prompt you are composing sits at the bottom of the panel, under a rule,
with the newest transcript line directly above it. It wraps. A prompt
several sentences long grows the composer upward, indented under its own
`>`, with the transcript giving up the rows:

```
> summarize the retry policy in the client, then rewrite it to
  back off exponentially and cap at thirty seconds, and leave the
  existing tests passing
```

The composer never takes more than half the rows the panel has left after its
border, header, and whichever of the accounting row and the crash banner are
showing. It scrolls inside them after that, so the end of what you are typing is
always the last row on screen, and the transcript keeps as many rows as the
composer, however long the prompt gets. On a panel too short to hold that
chrome and one transcript line, the transcript goes first and the prompt row
last. While the agent is waiting on a permission, the option you answer with
outlasts the prompt row.

The transcript follows its newest line, the way a terminal does, so a
session hours long still shows you what just happened. To read back over
it, the focused panel scrolls:

| key | moves |
| --- | --- |
| `<PageUp>` / `<PageDown>` | a screen |
| `<C-u>` / `<C-d>` | half a screen |

Scrolling up holds the window where you left it, so an agent that keeps
talking leaves the text you are reading in place, and the last row says
so:

```
-- more below, <PageDown> follows again --
```

A page lands on the line directly above or below the one it came from, so
paging up to the start of a session and back down shows you every line of
it.

Scrolling back down to the newest line resumes following, and so does
submitting a prompt. These are named keys the composer cannot type, so a
half-written prompt survives a scroll.

`<C-d>` is the one key with two jobs: while the crash banner is up it
dismisses the banner (which is what the banner itself says), and it scrolls
once the banner is gone. An unanswered permission request owns the panel's
keys while it is up, so none of the four scroll then. An open review leaves
them alone: it is read and decided in the file itself, so the panel beside
it scrolls the way it always does.

## Panel width

The focused panel resizes where it stands, 5% of the terminal per press:

| key | does |
| --- | --- |
| `<S-Right>` or `<C-w>>` | one notch wider |
| `<S-Left>` or `<C-w><` | one notch narrower |

The width holds between 15% and 70% and lasts the session. Close the panel
and reopen it and it comes back the width you left it at. None of them is a
key the composer can type, so a half-written prompt survives a resize: the
chord's `>` goes to the width while `<C-w>` is waiting on it, and to the
prompt at any other time. They work while a permission request is up.

The file tree resizes with the same keys, and `[keys]` rebinds them for
both; see [keymaps.md](keymaps.md).

`<C-w>m` enters resize mode, and dragging the panel's inner edge with the
mouse sets its width; see [Resize mode](keymaps.md#resize-mode).

The width a session *starts* at is `view.toml`'s, and the file tree has the
same key beside it:

```toml
[ui.surfaces.agent]
size = 40                  # percent of the terminal; 15..70, default 30

[ui.surfaces.tree]
size = 25
```

Both are optional, and neither can fail your config: a whole number
outside the range opens at the nearest end, and a fractional or
non-numeric value opens at the default and tells you so.

## Several agents

`<leader>an` (`:View ai new`) starts another agent in the panel with the
cursor in its prompt. The agent you were talking to keeps running, with its
transcript, its question and a half-written prompt kept for you. Up to eight
agents run at once, and a ninth is refused:

```
Eight agents are running, the most view runs at once. :View ai end ends the one in front
```

`<leader>aa` (`:View ai agents`) lists them in the panel, titled `Agents`,
the one waiting on you first. Then come those that crashed, those that
finished while you were elsewhere, those still working, and those doing
nothing. A waiting row names the file and line the agent asks about and its
question. The selected row's file and line are repeated on a line of their
own under the rows, and the keys sit at the bottom:

```
2  waiting  src/client.rs:42  Allow write to src/client.rs?
1  running
3  idle
src/client.rs:42
<CR> open  x end  j/k move  q back
```

| key | does |
| --- | --- |
| `j` | select the next agent |
| `<Down>` | select the next agent |
| `k` | select the previous agent |
| `<Up>` | select the previous agent |
| `<C-d>` | select half a screen further down |
| `<C-u>` | select half a screen further up |
| `<PageDown>` | select a screen further down |
| `<PageUp>` | select a screen further up |
| `gg` | select the first agent |
| `<Home>` | select the first agent |
| `G` | select the last agent |
| `<End>` | select the last agent |
| `<CR>` | bring the selected agent to the front and open what it is asking about |
| `x` | end the selected agent |
| `q` | close the list |
| `<Esc>` | close the list |

`<CR>` on a waiting agent opens its review, or the file and line its question
names with the question left in the panel. On any other agent it shows that
agent's conversation. `<leader>aa` pressed again closes the list. While a
permission request is up and more than one agent runs, `a` in the panel opens
the list too.

An agent that starts waiting while you are talking to another says
`Agent 2 is waiting on you` in a notice. One that crashes says
`Agent 3 crashed:` and the error, followed by the last few lines the agent
wrote to its error output.

`<leader>ax`, `:View ai end` and `x` in the list end an agent: its process
stops and its slot is free. An agent that is waiting on your answer, has
changes you have not reviewed, is still working, or has a prompt you have not
sent asks for a second press:

```
Agent 2 has changes you have not reviewed. Press again to end it
```

Any other key you press in between drops the request. Ending it says
`Agent 2 ended`.

One review is open at a time, and one more waits behind it. A change an agent
proposes while both places are taken waits for one to free, and its row reads
`waiting` with the file. For the agent in front a notice says so:

```
The AI agent's changes to src/lib.rs wait until a review closes.
```

The front agent's change opens when a review closes. Another agent's change
opens when you pick that agent from the list while a review is free. An
agent holds two such changes at most, and a third is dropped with a notice.
The changes an agent holds this way are dropped when that agent crashes.

To run one agent and have no list:

```toml
[ai]
fleet = false              # one agent per view; <leader>an and <leader>aa are unbound
```

`:View ai new` and `:View ai agents` then answer
`Agent list is off: set [ai] fleet = true`.

## Answering a permission request

An agent that needs your say-so before a tool call blocks on it, and the
request opens the panel where it can be seen. Every option the agent
offered gets a row, numbered in the order the agent sent them, with the
wire's own word for what it does in brackets:

```
Permission requested for Edit Taskfile.yml
  1 Deny (reject_once)
  2 Allow Once (allow_once)
  3 Always Allow (allow_always)
press a number, <Esc> cancels
```

You answer with the digit. `<Esc>` answers too, cancelling the request,
which is the one answer that exists whatever the agent offered. No letter
answers a prompt: the letters belong to the buffer, and the file beside the
panel stays an ordinary editable buffer while you read the question.

The colors carry the same split as the words, and the always-allow row takes
a color of its own.

### What an "Always" answer does

Claude Code is the agent view starts by default. With it, an always-allow
for a command is saved to the project's `.claude/settings.local.json`.
Later sessions in that project run the same command without asking. An
always-allow for an edit lasts until the session ends. Claude Code offers
no always-reject, and its deny answers the one request.

Another agent keeps its always answers its own way, and the option's name
says what the answer covers. view sends the answer you chose and answers no
later request for you, so any request the agent sends still opens the
prompt.

## Reviewing an agent's edits

An edit the agent proposes through ACP does not touch your buffer until
you accept it. The proposal opens as a review **in the file itself**: view
brings the target buffer up, marks what the agent would remove, shows what
it would put there, and puts your cursor on the first hunk.

```
  alpha
▶ beta                                    <- what the agent would remove
  hunk 1/1 -- <leader>ha accept  <leader>hx reject  <leader>hA accept all
  ]c next  [c prev  <leader>hq leave      <- the keys, on the hunk itself
  +BETA                                   <- what it would put there
  gamma
```

The rows the agent would remove are highlighted with `ViewReviewRemoved`, what
it proposes instead is a virtual line in `ViewReviewAdded`, the header naming
the keys is `ViewReviewHeader`, a hunk your own typing has moved under turns
`ViewReviewStale`, and the `▶` marking the current hunk is `ViewReviewSign`.
Those five groups view derives from your colorscheme's own `DiffDelete`,
`DiffAdd`, `DiffText` and `DiffChange` when the review opens, and re-derives
when you change colorscheme. A diff group that defines the background a diffed
row sits on hands that background over as it stands; where the color a row would
be filled with is a foreground (a group with no background, or a reverse-video
one, as dracula's are, where nvim fills from the foreground), it is blended a
fifth of the way over your `Normal` background, so those schemes tint the rows.
The text on those rows is the first color that reads on them: the diff group's
own paired color, then your `Normal` foreground, then plain black or white,
whichever comes first at 3:1 contrast or better. The `▶` is drawn on the
header's own background over the whole sign column, and keeps your theme's diff
accent over it wherever that accent reads. A review reads as your theme's diff
colors and the row under it keeps its own syntax highlighting. The review is
drawn in the window the file is already in, and it scrolls, folds and wraps the
way the rest of the buffer does. Nothing is written until you accept something.
The `▶` on the current hunk needs a sign column to land in; with `signcolumn=no`
it is simply absent, and the keys are still named. The header takes two rows
in a wide window. In a window too narrow for every key, each row drops whole
keys from its end, and `<leader>hA accept all` goes first. The hunk's position
and the way out, `<leader>hq leave`, stay at every width. Where
`<leader>ha accept` no longer fits beside the position it takes a row of its
own. A window narrower than a key shows the key over its word, `<leader>hq`
over `leave`. The header follows the window as it is resized or split, and as
the agent panel opens and closes beside it. Two windows showing the file each
show the header for their own width.

The reviewed buffer stays an ordinary editable buffer, where every nvim key
still does what it always did, so the review's own vocabulary is mapped out
of the single-letter space, buffer-locally, for as long as the review is
open:

<!-- generated from review_keys() -->
| key | does | command | `[keys]` id |
| --- | --- | --- | --- |
| `<leader>ha` | accept the hunk under the cursor | `:View review accept` | `review_accept` |
| `<leader>hA` | accept every hunk still fresh, as one write | `:View review accept_all` | `review_accept_all` |
| `<leader>hx` | reject the hunk under the cursor | `:View review reject` | `review_reject` |
| `<leader>hR` | re-anchor a hunk your own edit moved under | `:View review rediff` | `review_rediff` |
| `<leader>hq` | leave the review, deciding nothing further | `:View review leave` | `review_leave` |
| `]c` | the next hunk still awaiting a decision | `:View review next` | `review_next` |
| `[c` | the previous hunk still awaiting a decision | `:View review prev` | `review_prev` |

`:View <Tab>` completes those command forms, feature then verb, and they are
what to reach for if `<leader>h` is already yours. One verb is command-only:
`:View review reject_all` throws the whole proposal away in one go.

Type over a hunk yourself and it goes *stale*: view will not write a
proposal against text that has moved, so a stale hunk offers `<leader>hR`
(re-anchor it against what the buffer now holds) or `<leader>hx` in place of
the accept it would have to refuse. Keep editing the same rows and even that
goes: once your own edits reach past the context the hunk was anchored on,
there is no text left to re-anchor it against, so its header drops the
re-diff and offers the reject alone. The panel keeps a one-line summary of
the review beside the buffer (which file, which hunk of how many, how many
are still undecided), so a scroll away from every hunk does not lose you the
review. The keys are on the current hunk's header in the buffer, and only
there, so a proposal is read and decided with no panel on screen at all.

A hunk whose rows the file no longer holds when the review opens is stale
from the start and cannot be accepted. When that is every hunk, a notice says
the change can no longer be applied, and `<leader>hx` or `<leader>hq` are what
is left. A file with `\r\n` or `\r` line ends or a byte order mark is
compared the way nvim holds its lines, and keeps its line ends when saved.
A file that mixes line ends, or a `\r` file of more than 1,000 lines,
opens every hunk stale. A proposal that changes only the line ends of a `\r`
file is announced as no change.

Keys pressed faster than the editor answers are applied in the order you
pressed them. An accept waits for the one before it to be written, and the
hunk it waits on says `queued` in its header. Pressing a key again for a
hunk already queued does nothing. When the editor refuses a write because
the file moved, the rejects you made after it are applied, the accepts are
dropped, and a notice names the accepts to make again. When the review has
to read the file again first, a notice names every decision it dropped.
Once you leave a review, keys pressed while its last write waits do
nothing, and a notice says so. Ending the agent leaves its review the same
way.

When the file changes between the review opening and view starting to follow
its edits, the review reads the file again before you can accept anything.

When the reviews of one tool call have all closed and none of them accepted
a hunk, the agent's permission request for that call is answered with a
rejection for this one call. A request that offers no such option is
cancelled. Accepting any hunk leaves the request for you to answer.

When the editor does not confirm an accepted hunk in time, a notice says so
and the review reads the file again. A hunk the file holds counts as
accepted, and one it does not hold is offered again. When view loses track
of the change an accepted hunk made while other hunks are still open, a
notice says so and the review reads the file again before you can accept
another.

If the editor restarts while a review is open, the review opens again on the
same file in the new editor once it has started. A hunk whose write had not
been confirmed counts as accepted when the file holds it, and is offered again
otherwise. When the file no longer holds a hunk you accepted, the review
closes and the transcript names the hunk. If the file cannot be opened there,
the review closes and the transcript says nothing more was written.

When you detach from a session or connect to another one, the review's
marks and keys leave the file in the session you left, and the keys they
replaced come back, apart from a key you mapped again during the review. A
buffer the review opened there closes when no window shows it, it is not
listed, it holds no unsaved change and no other view is attached. Another
view's review stays as it is.

A file the agent names is written relative to your working directory, or
to `~` when it is outside it. The transcript row for the agent's edit shows
the file and how many lines it adds and removes, then the first changed
lines:

```
src/client.rs +2 -1
-    retries: 5,
+    retries: 8,
+    backoff: Backoff::Exponential,
```

An accepted review is one undo entry of its own, separate from your own
preceding edit: a single `u` retracts the whole thing.

Where the file opens, when it was not already on screen, is yours:

```toml
[ai.review]
open_target = "current"    # "current" (default) or "split"
```

`current` puts the review in the window you were in; `split` opens one
beside it and leaves the window you were reading in where it was.

## How an agent's writes reach your buffers

An agent can touch a file two ways, and view treats them differently:

- **Routed through ACP** (`fs/write_text_file`): the agent asks, view
  replaces the text of the buffer nvim holds for that file and saves it. You
  see this the same way you see any other buffer change. The write is
  refused when the buffer has changes you have not saved, when the buffer
  changed since the agent last read it, when the file is read-only, or when
  the file changed on disk by the same test `:checktime` uses. The agent
  gets an error and a notice names the file. A buffer that already holds
  exactly the agent's text is saved as it is, unless the file changed on
  disk. A file with a byte order mark, another encoding or other line ends
  keeps them.
- While a review of a file is open or waiting, an agent's write to that same
  file, by any path that reaches it, waits until the review closes. It is
  then saved as it is when it matches what the buffer holds after your
  accepts, and otherwise goes through the checks above.
- **Out-of-band**: an agent's own shell tool (`sed`, `cat >`, a build
  script, `git checkout`) writing or removing a file directly. No ACP
  message describes this, and no client can see it as it happens. While
  an agent session is running, a filesystem watcher over the trusted
  project root notices the write, or the removal, and drives nvim's own
  `:checktime` for it, the same mechanism that already runs when you
  switch back to view after editing a file in another terminal.

### When the watcher is running, and what it covers

The watcher exists for the agent's blind spot, so it lives and dies with
the agent session:

| | detected? |
| --- | --- |
| an agent session is running | yes, anywhere under the trusted project root |
| no agent session has started yet, or the last one ended | no |
| a path outside the trusted project root | no |
| `.git/`, `target/`, `node_modules/`, `.venv/`, or anything your `.gitignore` covers | no |

A file being deleted counts as a change like any other: it is noticed on the
same terms, and the notice below is what answers it. A tool that *replaces* a
file is a save, and reads as one: whether it renames a temp file over the target
or unlinks the target and writes it again, what you get is the ordinary reload.
A save of the second kind can be caught between its two halves, since the file
really is missing for the moment between the unlink and the rewrite. A path that
reads as missing is checked once more, a fraction of a second later, and only a
path that is still missing then is mentioned at all. A file that stays missing
for longer than that is mentioned, and its notice comes down as soon as any
later check reads the path again.

Editing a file in a second editor, or a `git` command in another terminal,
is detected on exactly those terms: during a session, inside the root,
outside the skipped directories. With no session running, view notices the
change the way nvim always has: when you next write, reload, or switch to
that buffer.

Coming back to view's window from another one checks every file a window
shows, with or without a session and wherever the file is. A buffer with
nothing unsaved is read again. A buffer with unsaved text gets a question
with two answers: reload the file and discard the text, or keep the text. A
file that was deleted, or replaced by something that is no file, is left as
it is and nothing is said. Inside tmux, coming back is noticed while tmux's
`focus-events` is `on`.

If the watcher cannot cover the whole root, most often because the
operating system's own limit on watched directories was reached
(`fs.inotify.max_user_watches` on Linux), view says so:

```
Changes made to files outside this session may go unnoticed: the
platform's watch limit was reached while registering
/home/you/project/crates (raise fs.inotify.max_user_watches); writes under
it, and under everything not yet registered, will not be noticed.
```

Both paths end up in the same place, nvim's own file-changed handling, so
the outcome depends only on the buffer's own state when the write lands:

| buffer state | outcome |
| --- | --- |
| not open in any buffer | nothing. No UI, nothing to reconcile |
| open, no unsaved edits of yours | reloaded silently, showing the new content |
| open, with unsaved edits of yours | a prompt, since neither answer is safe to pick for you |

The prompt only appears for the third case, when your own edits and an
external change to the same file both exist at once:

```
/path/to/file.rs changed outside view while the buffer had local edits.
Reload and discard the local edits, or keep them and ignore the external
change?
```

- **Reload** discards your local edits and takes the file's current
  on-disk content.
- **Keep local** leaves your edits exactly as they are and ignores the
  external change; the file on disk is not touched by this choice.

If the path is no longer a readable file (removed, or now holding a
directory, a symlink to nothing, a socket, a device, or a pipe), nothing is
read from it at all, whether view noticed the write by itself or you asked
for the reload. Nothing is reloaded and nothing is lost; view says so, once
the second look above confirms it, so you have it before your next `:w`.

With unsaved edits in the buffer, those edits are now the only copy:

```
File /home/you/project/src/lib.rs is no longer a readable file on
disk. Nothing was reloaded, and your buffer still holds your edits.
```

Without them, the buffer is holding whatever it last read, and view says
exactly that:

```
File /home/you/project/src/lib.rs is no longer a readable file on
disk. Nothing was reloaded, and the buffer still holds the content it last read.
```

This case never opens the prompt: a path that cannot be read has no reload
to offer.

If the re-read is refused for some other reason, view says that too, and
the notice names the refusal. A re-read that fails part way through can
leave the new content or an empty buffer, so the notice tells you to check
the buffer before you save over the file.

Once view knows a file changed on disk, an agent's shell command, a `git`
operation in another terminal, and a second editor all take the identical
path through nvim's own file-changed handling. What differs is whether view
found out at the time; see the table above.

## Where the adapter comes from

The claude-code agent runs through an adapter, an npm package pinned to one
version. A release archive carries the tarball of that package in
`libexec/view/adapters/`, beside the engine. The first time the agent panel
opens, view checks the tarball against the pinned checksum, unpacks it and
installs the packages it needs with npm. That install reads the npm registry,
so the first use needs a network connection. view keeps the tarball and the
installed copy in your cache folder, and later sessions start from there,
including a view run from outside the archive.

A view built from source carries no tarball. It downloads the pinned tarball
on first use, checks it the same way and keeps it in your cache folder.

A bundled tarball that fails the check stops the agent with a message that
names the file. Reinstall view from its release archive to repair it.

`view doctor ai` shows where the adapter comes from:

| The adapter row says | What it means |
|---|---|
| `bundled with this install` | the tarball the release carries is used |
| `already fetched` | an earlier run downloaded it, or copied it from a release, into your cache folder |
| `fetched on first use` | view downloads it when the panel first opens |
| `installed` alone | its packages are in place and its tarball is gone from your cache folder, so view downloads the tarball again when the panel next opens |
| `the bundled tarball is refused` | the tarball the release carries fails the check or cannot be read |
| `no cache folder` | none of `XDG_CACHE_HOME`, `HOME` and `LOCALAPPDATA` is set, so view has nowhere to unpack the adapter |
| `could not be checked` | anything else; the line under the row says what |

A row that ends in `installed` has its packages in place and needs no npm.

## Protocol version

view speaks version 1 of the Agent Client Protocol. On 2026-12-04 the
protocol's site (agentclientprotocol.com/protocol/initialization) listed 1
as its only version. When an agent answers with another version, or with
none, view stops the agent before a session starts and says why:

```
The AI agent failed to start: the agent speaks protocol version 2 and view speaks version 1.
```

The panel's error row shows the same reason. `view doctor ai` prints the
version view speaks. `:View doctor` shows the version each agent in the session
agreed, and in a remote session that the agent is off.

With `VIEW_LOG` set (see [debugging](debugging.md)), the line for each
session that starts names the version its agent agreed to:

```text
1840 ai agent=1 SessionReady { session_id: "sess_1", agent: "Claude Code", protocol_version: 1 }
```
