# Recording the README pictures

Each animation and the screenshot on the README is recorded by one script under
`scripts/dogfood/tapes/`. Each script runs view under your own config. Most of
them run it inside tmux and record the pane with vhs, and `pictures.sh` and
`videos.sh` record kitty as the section on pictures and video says.

## What a recording needs

| tool | version |
|---|---|
| vhs | `v0.11.0-view1`, built by `scripts/dogfood/vhs/build.sh` |
| tmux | 3.7 or later |
| font | JetBrainsMono Nerd Font |

`scripts/dogfood/vhs/build.sh` downloads vhs v0.11.0, applies
`scripts/dogfood/vhs/view-capture.patch` and installs the result as
`~/.local/bin/vhs`. Stock vhs reads the cursor and the text of each frame in two
separate calls, and a frame drawn between them records the previous cursor over
the new text, so the patch reads both in one call.

```sh
scripts/dogfood/vhs/build.sh
```

`~/.local/bin` goes ahead of any other vhs on your `PATH`. A tape stops before
it records when its vhs reports another version or its tmux is older than 3.7,
and it names the binary and the version it found.

## Pictures and video

`pictures.sh` and `videos.sh` run view in kitty on an X display of their own
and grab that display with ffmpeg, so the gif shows the pictures kitty draws.
They run on Linux and need these beside the font above:

| tool | used for |
|---|---|
| Xvfb | the X display |
| kitty | the terminal |
| ffmpeg | the grab, the gif and the video `videos.sh` plays |
| magick | the picture `pictures.sh` opens |
| mpv with libmpv | the player `videos.sh` opens |

## Recording one

```sh
task build
scripts/dogfood/tapes/tiled-panes.sh
```

A tape writes over the file the README shows, or to the path given as its first
argument.
