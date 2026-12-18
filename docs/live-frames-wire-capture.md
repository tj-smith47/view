# Wire capture: a live-frames tile on kitty

Captured live on 2026-12-17 against kitty 0.45.0 under Xvfb on Linux, with
nvim 0.12.4 and the user's own config, from a build of commit `2215ea76`
with the change that holds a tile's paint until nvim has closed its window.
Source of truth for the bytes view writes to a terminal that shows pictures
while a media tile plays frames: the probe that picks the medium, the
placeholder cells, each frame's transmission and placement, and the delete
when the tile closes. The writer is
`crates/view-tui/src/terminal/graphics/live.rs`.

## Capture method

view ran from the bench build (`target/taps/release/view`, the `bench-taps`
feature) with `VIEW_LIVE_STUB_FPS=30`, so the tile's frames came from the
stub producer in `crates/view/src/media/pane/stub.rs`: one solid colour per
frame, a new colour each time. The tile was windowed beside a Rust file
(`VIEW_UI_SURFACES_MEDIA_PLACEMENT=windowed`) in a kitty window of 211x53
cells, 1900x1060 pixels at 11 pt.

The session typed `:e talk.mp4`, waited three seconds, and pressed `q`.
Every byte view wrote was kept twice:

- **kitty's dump.** `kitty --dump-bytes`, the bytes kitty parsed.
- **script's log.** view ran under `script -q -f --log-out --log-timing`,
  whose timing file stamps each write. The two files hold the same 179769
  bytes of view's output.

Two files made from those logs sit beside this page:

| file | holds |
| --- | --- |
| `live-frames-wire-capture.events.txt` | every graphics command and synchronized-output bracket, in order, with its byte offset |
| `live-frames-wire-capture.cadence.txt` | the frame count and the gaps between frames |

In the samples below the escape byte is written `\e`, the base64 payload of
a temp-file path is decoded beside it, and a run of placeholder cells is
cut after five. Nothing else is changed.

## The probe asks for both media at startup

Before the first screen view sends two one-pixel queries with `q` unset, so
kitty answers each. `i=31` transmits its pixel inline and `i=32` from a
file under `/tmp` whose name holds `tty-graphics-protocol`.

```
\e_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\e\
\e_Gi=32,s=1,v=1,a=q,t=t,f=24;<path>\e\
  path = /tmp/view-tty-graphics-protocol-25086-probe
```

The session's log recorded both answers in time:

```
caps tier=Full ... kitty_graphics=true picture_files=true ... source=probed
```

## The placeholder cells are written once

The tile's 102x49 cells are filled with kitty's placeholder character
U+10EEEE once, in the synchronized block before the first frame. Each cell
carries the image id in its foreground colour (`38;2;0;0;1`, id 1), the
placement id in its underline colour (`58;2;0;32;108`, 8300), and its row
and column as two combining marks.

```
\e[?2026h\e[3;108H\e[38;2;0;0;1m\e[58;2;0;32;108m
U+10EEEE U+0305 U+0305  U+10EEEE U+0305 U+030D  U+10EEEE U+0305 U+030E ...
```

The block holds 4998 cells, one per cell of the tile. No later block
rewrites them while the tile plays.

## Each frame is one transmission and one placement in its own block

Every frame is a synchronized block holding two graphics commands: the
frame's pixels from a temp file, and a placement of image 1 over the
placeholder cells.

```
\e[?2026h
\e_Ga=t,f=32,s=918,v=980,i=1,t=t,q=2;<path>\e\
  path = /tmp/view-tty-graphics-protocol-26977-1-1
\e_Ga=p,U=1,i=1,p=8300,c=102,r=49,q=2\e\
\e[?2026l
```

- `f=32` is RGBA at the tile's pixel size, 918x980.
- `t=t` names a temp file, which kitty deletes once it has read it. The file
  name ends in two numbers, and the second counts frames (`-1-1`, `-1-2`,
  ...). No frame file was left under `/tmp` after the run.
- `q=2` keeps kitty from answering, so no reply reaches view's input.
- `U=1` places the picture through the placeholder cells, `c=102,r=49`
  covering the tile.

Empty synchronized blocks (`\e[?2026h\e[?2026l`) sit between some frames.

## Thirty frames a second

script's timing file stamps 94 transmissions over 3.097 seconds:

```
transmissions 94 placements 94
first 3.923s last 7.021s span 3.097s
gap p50 33.3 ms p90 35.0 ms max 37.4 ms
rate 30.0 per second
```

The stub was asked for 30 frames a second, the same as the cap a video run
starts with.

## Closing the tile deletes the image

`q` in the tile ends the run. The last frame is followed by one delete of
image 1 and its placements, in a block of its own.

```
\e[?2026h
\e_Ga=d,d=I,i=1,q=2\e\
...
```

The rest of that block draws the Rust file at the full width: on its tenth
row the frame's sides stand in columns 2 and 210 of 211. No placeholder
cell is written after the delete.

## The medium on a slow start

On a busy host kitty can reach the startup probe after view has stopped
waiting for it. Its answers then arrive while the session runs and are
logged as late. view keeps the file the `t=t` query names until kitty's
answer to the fence arrives, so kitty finds the file when it reaches the
query and answers `OK`.

Both runs below were taken under `--clean`, with `TMPDIR` set to a scratch
directory, in a kitty window of 211x58 cells. A pty relay between kitty and
view held view's first 150 ms of output back, so kitty received the probe
after the startup window.

A release build of view from before 2215ea76 logged:

```
59 startup ... caps tier=Standard ... kitty_graphics=false picture_files=false fence_seen=false ...
147 startup caps tier=Full ... kitty_graphics=false picture_files=false answered late
148 startup caps tier=Full ... kitty_graphics=true picture_files=false answered late
```

All 49 frames of that session went inline at 313x156 pixels, and kitty scaled
them to the tile:

```
\e_Ga=t,f=32,s=313,v=156,i=1,q=2,m=1;<base64>\e\
\e_Gm=1,q=2;<base64>\e\
...
\e_Gm=0,q=2;<base64>\e\
\e_Ga=p,U=1,i=1,p=45090,c=144,r=36,q=2\e\
```

A debug build of this change logged:

```
60 startup ... caps tier=Standard ... kitty_graphics=false picture_files=false fence_seen=false ...
151 startup caps tier=Full ... kitty_graphics=false picture_files=false answered late
159 startup caps tier=Full ... kitty_graphics=true picture_files=true answered late
```

All 104 frames of that session went from temp files at the tile's size, 1296x648
pixels:

```
\e_Ga=t,f=32,s=1296,v=648,i=1,t=t,q=2;<path>\e\
  path = <scratch>/view-tty-graphics-protocol-295838-1-1
\e_Ga=p,U=1,i=1,p=45090,c=144,r=36,q=2\e\
```

## What the code relies on

| fact | what the writer does |
| --- | --- |
| kitty answers the `t=t` probe when it can read the file | it sends frames from temp files when `picture_files` is set, and inline otherwise |
| kitty reads the `t=t` probe's file when it reaches the query, which on a busy host is after the startup window | it keeps that file until kitty answers the fence, and removes it at exit where that answer never comes |
| kitty deletes a `t=t` file whose name holds `tty-graphics-protocol` | it writes each frame to a new file under that name, keeps the last few paths, and removes any of them still present as the list moves on and when the stream ends |
| the placeholder cells stay valid across transmissions of the same id | it writes the cells once and sends only the pixels and the placement per frame |
| `q=2` silences every reply | nothing kitty writes back reaches the input parser while a tile plays |
| `a=d,d=I` removes an image and every placement of it | the tile's close sends one delete for its id |
