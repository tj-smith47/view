# The browser

The browser tile shows a web page beside your code: the docs of the crate
you are using, a page your dev server serves, an issue you are working
from. You read it and drive it with vim keys, and your editor stays where
it was.

## Opening it

| command | does |
| --- | --- |
| `:View browser open docs.rs` | opens the address in the tile, starting the browser when none is open |
| `:View browser open` | opens `[browser] home` |
| `:View browser focus` | puts your keys in the tile, opening it on `[browser] home` when it is closed |
| `:View browser` | the same as `:View browser focus` |
| `:View browser close` | stops the browser and closes the tile |

One tile is open at a time. An open while it is open sends the open tile
to the new address and puts your keys in it. The page's title stands on
the tile's frame and its address on the bottom edge.

```toml
[browser]
enabled = true          # false: :View browser answers with a notice
# binary = "chromium"   # a path, or a name looked up on PATH
profile = "ephemeral"   # or "persistent"
home = "about:blank"    # the page :View browser opens on
```

Each setting is described in [`view.toml.example`](../view.toml.example).

## Addresses

| you type | the tile opens |
| --- | --- |
| `docs.rs` | `https://docs.rs` |
| `localhost:8080/api` | `http://localhost:8080/api` |
| `127.0.0.1:3000` | `http://127.0.0.1:3000` |
| `[::1]:8080` | `http://[::1]:8080` |
| `HTTPS://example.org` | `https://example.org` |
| `about:blank` | the empty page |

- A bare host or word opens over https.
- A bare host on this machine opens over http: `localhost`, any address in
  `127.0.0.0/8`, and `[::1]`, each with any port and path.
- Only http, https and `about:blank` addresses open. `file:`,
  `javascript:`, `data:`, `chrome:`, `view-source:` and every other scheme
  are refused with a notice naming the scheme.
- An IPv6 address goes in brackets, as in `[::1]:8080`.
- An address with a user name or password before its host is refused.
- An address holding a control character is refused.
- A space after the host is sent as `%20`, so a search typed into an
  address reaches the page.

On the command line the editor reads `|` as the end of a command and `"`
as the start of a comment, so an address holding either is cut there. `o`
in the tile takes any address as you type or paste it.

## Keys

The tile has four modes. The bottom edge names the mode you are in, and
says nothing in normal mode.

| mode | bottom edge | keys go to |
| --- | --- | --- |
| normal | | the tile's own keys, below |
| insert | `insert` | the page, until `<Esc>` |
| open | `open` | the address you are typing |
| hints | `hints` | the labels over the page |

In normal mode:

| key | does |
| --- | --- |
| `j` | scroll down |
| `k` | scroll up |
| `<C-d>` | scroll half a screen down |
| `<C-u>` | scroll half a screen up |
| `gg` | scroll to the top of the page |
| `G` | scroll to the bottom of the page |
| `f` | show a label over every link, button and field on screen; type a label to click it |
| `i` | type into the page: every key goes to it until `<Esc>` |
| `o` | open an address, typed on the tile's bottom edge and opened with `<CR>` |
| `H` | go back a page |
| `L` | go forward a page |
| `r` | load the page again |
| `yy` | copy the page's address, to the system clipboard and to the terminal |
| `q` | close the browser |
| `<Esc>` | close the browser, or in a window of its own go back to the window you came from |

`:` opens the command line from the tile. After the first `g` or `y`,
`<Esc>` drops it alone. In a window of its own, the `<C-w>` window
commands work as they do in any other window, and so do the resize keys
under [Resizing the sidebars](keymaps.md#resizing-the-sidebars).

In insert mode every key but `<Esc>` goes to the page, and so does a
paste. `<C-z>` goes to the page as well.

In open mode the bottom edge shows the address as you type it:

| key | does |
| --- | --- |
| `<CR>` | opens the address |
| `<Esc>` | drops it |
| `<BS>` | deletes the last character |
| `<C-u>` | deletes all of it |

A paste goes into the address, `|` and `"` included.

## Link hints

`f` labels each link, button and field on screen that you can see and that
nothing covers. A label is a few letters from the home row, drawn in your
theme's accent: `a`, `s`, `d`, `f`, `g`, `h`, `j`, `k` and `l`. A page
shows at most 300 labels, the first 300 in reading order.

- Typing a label clicks the middle of its element where it stands at that
  moment. Upper case types the same label.
- The labels left are the ones that start with what you typed. `<BS>` takes
  back the last letter.
- `<Esc>`, or a letter no label goes on with, puts the labels away without a
  click.
- `:` and the window keys work as they do without labels, and put the
  labels away.
- The labels go away when the page scrolls under the mouse wheel, when you
  click the page, when the page changes, when the tile is resized, and when
  your keys move out of the tile.

Links inside open shadow roots get labels. Links inside a frame embedded
in the page get none; click those with the mouse.

| notice | when |
| --- | --- |
| `No link, button or field is on screen to label.` | the page has nothing on screen to label |
| `The page could not be looked at for links to label.` | the page did not answer the request for its links |
| `That label's element is gone or covered; nothing was clicked.` | the element went away, left the screen or was covered before the click |

## Mouse and wheel

A click, a drag, a release and a move over the page go to the page at the
point under the pointer. A drag that starts on the page stays with it to
the page's edge. A click on the page of a tile that does not hold your
keys gives it your keys. Each notch of the wheel scrolls the page under
the pointer three lines, up and down or left and right.

## How the page is drawn

The page is laid out at about the size of a window covering the tile. It
is as wide as the tile's columns at your terminal's cell width in pixels,
or ten pixels a column when the terminal reports none, and it has the
shape of the tile's drawing area. A page is laid out at least 200 pixels
on its shorter side and over at most the pixels of a 1920 by 1200 window,
scaled to fit with its shape kept.

A terminal that shows pictures draws the page in pixels. Any other
terminal draws it in coloured half blocks, two to a cell, so small text
cannot be read there. When the tile is resized the page is laid out again
at the new size.

Inside an ssh login, and on a terminal that shows pictures but reads no
picture files, each frame of the page is drawn at most 49,152 pixels
large, about 295 by 166 on a 16:9 tile. Small text cannot be read there
either. On a terminal slow to take each frame, such as one at the far end
of a slow link, the page is shown at fewer frames a second, and the keys
you type reach the editor while it changes.

When the browser holds a page hidden and has drawn nothing of it, the tile
says so:

```
The browser is not drawing this page: it reports the page hidden at <width> by <height> pixels
```

A page that offers a light and a dark look shows the one that matches your
theme from the first page it shows, and changes when your colorscheme does.

## Which browser runs

The tile runs a Chromium-family browser installed on your machine. view
never downloads one. With no `[browser] binary`, it takes the first of
these it finds:

1. On `PATH`, in this order: `chromium`, `chromium-browser`,
   `google-chrome-stable`, `google-chrome`, `brave-browser`,
   `microsoft-edge-stable`. Only absolute directories of `PATH` are
   searched.
2. On macOS, in `/Applications` and then `~/Applications`: Chromium, Google
   Chrome, Brave Browser, Microsoft Edge.

`[browser] binary` names the browser yourself. A path is run as written.
A bare name is looked up on `PATH`.

```toml
[browser]
binary = "/opt/chromium/chrome"
```

A browser installed as a snap or a Flatpak may keep view's pipe to it from
working. view says so when it finds one, and suggests a browser installed
outside the package.

## The profile

| `[browser] profile` | where it lives | kept |
| --- | --- | --- |
| `"ephemeral"` (default) | `~/.local/state/view/browser/run-<random>` | removed when the tile closes |
| `"persistent"` | `~/.local/state/view/browser/profile` | between sessions, logins and cookies included |

`$XDG_STATE_HOME/view/browser/` takes the place of
`~/.local/state/view/browser/` when `XDG_STATE_HOME` is set. Each profile
folder is readable by you alone. An ephemeral profile a view left behind
when it ended without closing its tile is removed the next time a tile
opens. view refuses a persistent profile that is a link, or a folder
another user owns, and says to move it away.

Closing the tile ends an ephemeral profile's browser at once. A persistent
profile's browser is given up to 1.5 seconds to save the profile and exit.
Quitting view with the tile open waits up to 2 seconds for a persistent
profile's browser to save, and up to half a second for an ephemeral one.
A persistent profile is used by one browser at a time: a tile opened while
the browser before it is still saving waits for it, and a tile opened while
another view's browser holds the profile closes with a notice.

## What the tile refuses

- Downloads are refused.
- A page's request for a permission, such as the camera, the microphone or
  your location, is refused.
- An address outside http, https and `about:blank` is refused when you
  type it.
- A page you open can go on to any address.
- A new tab or a popup the page opens at an http or https address moves the
  tile to that address, and the new tab is closed. One at any other address
  is closed.
- The browser runs with its sandbox on, and view does not start it while
  view runs as root.
- view drives the browser over a pipe of its own. The browser opens no
  debugging port.

## Restart, connect and detach

The page stays through `:restart`, through `:connect`, and through a `:detach`
in a session that is not detachable, where view stays attached. In a
`--remote` session that is not detachable, `:detach` and `:connect` restart
the editor, and the page stays. The browser keeps running through each, on the
same page. Labels standing at that moment are put away. In a window of its
own, its window opens again in the editor view shows after. [Tile
kinds](tiled-ui.md#tile-kinds) lists what every other tile does at the same
moments.

## Placement

The browser is a float by default. Under `[ui.surfaces.browser]`,
`placement = "windowed"` opens it in a window of its own.

```toml
[ui.surfaces.browser]
placement = "overlay"   # or "windowed"
anchor = "center"       # windowed: left | right | top | bottom
# size = 70             # 70 floating, 50 windowed
```

## When it does not open

The tile closes and a notice says why. The notices you can meet:

| notice | what to do |
| --- | --- |
| `The browser is off. To use it, set [browser] enabled = true in view.toml.` | set `[browser] enabled = true` |
| `No Chromium-family browser found (searched ...). Install chromium or set [browser] binary.` | install one, or name yours in `[browser] binary` |
| `[browser] binary is ..., which is no program view can run. ...` | fix the path or name |
| `Chromium will not run sandboxed as root, and view will not turn its sandbox off. ...` | run view as a normal user |
| `The browser tile is not available on Windows yet.` | use Linux or macOS |
| `The browser has no folder for its profile. Set XDG_STATE_HOME or HOME.` | set either variable |
| `The browser's profile ... is in use by the browser of another view. ...` | close that view's browser tile |
| `The browser at ... closed its debugging pipe before answering. ...` | name a current Chromium-family browser in `[browser] binary` |
| `The page crashed. Open it again with o.` | open the page again |
| `The browser stopped (exit code N).` | the browser exited on its own |

## Limits today

- The browser tile does not open on Windows.
- A link inside an embedded frame gets no label.
- On a terminal that shows no pictures, small text cannot be read.
- Inside an ssh login, and on a terminal that shows pictures but reads no
  picture files, small text cannot be read.
- One browser tile is open at a time.
