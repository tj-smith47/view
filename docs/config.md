# view.toml reference

Every key view reads, with its flag, its variable and the value view uses
when the key is left out. No key is required: an empty or missing file gives
the defaults below. [`view.toml.example`](../view.toml.example) writes most
keys at their default. It writes `native.tabline`, `browser.binary`,
`engine.appname`, the `size` of the notifications, image, media and browser
surfaces and every `[keys.desktop]` chord as commented lines.

## Where the file lives

view reads the first of these that applies:

1. `$XDG_CONFIG_HOME/view/view.toml`
2. `$HOME/.config/view/view.toml`
3. `%APPDATA%\view\view.toml`

A variable set to an empty string counts as unset. A missing file gives the
defaults. `--config PATH` names another file for one session.

## Which value wins

Each key takes the first answer from this list:

1. its flag, where the key has one
2. its variable, `VIEW_` followed by the table and the key in capitals, with
   `_` for every dot: `[ui.surfaces.tree] size` is `VIEW_UI_SURFACES_TREE_SIZE`
3. the line in `view.toml`
4. the default in the tables below

An empty `VIEW_*` variable is ignored. The `VIEW_KEYS_DESKTOP_*` variables
are the exception: an empty one unbinds its chord.

`--clean` reads no `view.toml`, no `VIEW_*` variable and none of your nvim
config. Flags still apply. `view doctor config` prints the value each key
has in this run and the layer that set it.

A default that depends on the machine says what it is read from.

## A value view cannot use

A value of the right kind that view cannot use, such as `anchor = "up"` on
the tree, is reported when view starts. That key answers from the layer
below it and every other key of the file still applies.

A table or key view does not read, such as `[natve]` or `pickr = false`, is
skipped. view names it when it starts, with the closest name it reads, and
`view doctor config` lists it as a problem. Every other key still applies.
Past three such names, view names the first three and counts the rest.

A file that is not valid TOML, or gives a key a value of the wrong kind, is
not used at all. Every key of the file takes its default, `[ai]` included, and
view says so when it starts. Flags and `VIEW_*` variables still apply.
`view doctor config` reports the line and the key to fix.

A `--config` path with no file at it is refused: view does not start.

## Ranges

- Every `size` and `ui.surfaces.tree.hover_preview_size` is a whole
  percent, kept within 15 to 70. A number outside the range moves to the
  nearest end. A value that is not a whole number is reported and the layer
  below answers.
- `ui.surfaces.tree.hover_preview_ms` is a whole number of milliseconds, 0
  or more.
- `dvr.max_mb` is a whole number from 1 to 4096. A value outside it is
  reported and the layer below answers.

## [ui]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `tier` | `--tier` | `VIEW_UI_TIER` | `auto` | view uses the level the startup probe reports for the terminal. Values: `auto`, `full`, `standard`, `basic`. |
| `theme` | `--theme` | `VIEW_UI_THEME` | `auto` | view derives its look from the colorscheme your config ends on. A name runs that colorscheme in nvim. |
| `panes` | `--panes` | `VIEW_UI_PANES` | tiles, except under a tiling window manager, where it is nvim; read from the session's environment | view picks `tiles` or `nvim` from the session. `view doctor config` names what decided it. Values: `auto`, `tiles`, `nvim`. |
| `gaps` | none | `VIEW_UI_GAPS` | `true` | Tiles leave a gap between neighbouring frames. `false` has them share edges. |
| `fit_active` | none | `VIEW_UI_FIT_ACTIVE` | `false` | A window you move into keeps its width. `true` fits it to its longest visible line. |
| `pill_caps` | none | `VIEW_UI_PILL_CAPS` | `auto` | Round ends where the terminal draws box glyphs one cell wide, flat ends elsewhere. Values: `auto`, `round`, `flat`. |
| `tree_icons` | none | `VIEW_UI_TREE_ICONS` | `auto` | Nerd glyphs where the terminal draws box glyphs one cell wide, plain marks elsewhere. Values: `auto`, `nerd`, `none`. |
| `tile_titles` | none | `VIEW_UI_TILE_TITLES` | `{}` | A tile for a plugin's buffer, such as a file tree or an outline, is titled by its filetype. An entry keyed by that filetype gives it a title of your own. |

## [ui.tokens]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `accent` | none | `VIEW_UI_TOKENS_ACCENT` | `auto` | The active tile's frame takes its colour from your colorscheme. Six hex digits such as `#89b4fa` name it. |

## [ui.surfaces.tree]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `placement` | none | `VIEW_UI_SURFACES_TREE_PLACEMENT` | `overlay` | The surface floats over your buffer. `windowed` gives it a window in nvim's layout. |
| `anchor` | none | `VIEW_UI_SURFACES_TREE_ANCHOR` | `left` | The edge it opens at (left or right). |
| `size` | none | `VIEW_UI_SURFACES_TREE_SIZE` | `30` | Percent of the terminal width. Read under both placements. |
| `hover_preview_ms` | none | `VIEW_UI_SURFACES_TREE_HOVER_PREVIEW_MS` | `300` | A selection resting on a picture previews it after 300 ms. A whole number of milliseconds; `0` turns the preview off. |
| `hover_preview_size` | none | `VIEW_UI_SURFACES_TREE_HOVER_PREVIEW_SIZE` | `70` | The preview takes up to 70 percent of the terminal on each side. A whole percent, kept within 15 to 70. |

## [ui.surfaces.agent]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `placement` | none | `VIEW_UI_SURFACES_AGENT_PLACEMENT` | `overlay` | The surface floats over your buffer. `windowed` gives it a window in nvim's layout. |
| `anchor` | none | `VIEW_UI_SURFACES_AGENT_ANCHOR` | `right` | The edge it opens at (left or right). |
| `size` | none | `VIEW_UI_SURFACES_AGENT_SIZE` | `30` | Percent of the terminal width. Read under both placements. |

## [ui.surfaces.palette]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `placement` | none | `VIEW_UI_SURFACES_PALETTE_PLACEMENT` | `overlay` | The surface floats over your buffer. `windowed` gives it a window in nvim's layout. |
| `anchor` | none | `VIEW_UI_SURFACES_PALETTE_ANCHOR` | `center` | The edge it opens at (overlay: center, top or bottom; windowed: top or bottom, default bottom). |
| `size` | none | `VIEW_UI_SURFACES_PALETTE_SIZE` | `40` | Percent of the terminal height. Read under both placements. |

## [ui.surfaces.notifications]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `placement` | none | `VIEW_UI_SURFACES_NOTIFICATIONS_PLACEMENT` | `overlay` | The surface floats over your buffer. `windowed` gives it a window in nvim's layout. |
| `anchor` | none | `VIEW_UI_SURFACES_NOTIFICATIONS_ANCHOR` | `top-right` | The edge it opens at (overlay: a corner; windowed: left, right, top or bottom, default right). |
| `size` | none | `VIEW_UI_SURFACES_NOTIFICATIONS_SIZE` | `30` | Percent of the terminal width for a left or right window and of its height for a top or bottom one. Read only with `placement = "windowed"`; under `overlay` view reports it and the box keeps its fixed size. |

## [ui.surfaces.image]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `placement` | none | `VIEW_UI_SURFACES_IMAGE_PLACEMENT` | `overlay` | The surface floats over your buffer. `windowed` gives it a window in nvim's layout. |
| `anchor` | none | `VIEW_UI_SURFACES_IMAGE_ANCHOR` | `center` | The edge it opens at (overlay: center; windowed: left, right, top or bottom, default right). |
| `size` | none | `VIEW_UI_SURFACES_IMAGE_SIZE` | `70` | Percent of the terminal in each direction while floating and along the anchor's axis while windowed. The default is 70 floating and 50 windowed. |

## [ui.surfaces.media]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `placement` | none | `VIEW_UI_SURFACES_MEDIA_PLACEMENT` | `overlay` | The surface floats over your buffer. `windowed` gives it a window in nvim's layout. |
| `anchor` | none | `VIEW_UI_SURFACES_MEDIA_ANCHOR` | `center` | The edge it opens at (overlay: center; windowed: left, right, top or bottom, default right). |
| `size` | none | `VIEW_UI_SURFACES_MEDIA_SIZE` | `70` | Percent of the terminal in each direction while floating and along the anchor's axis while windowed. The default is 70 floating and 50 windowed. |

## [ui.surfaces.browser]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `placement` | none | `VIEW_UI_SURFACES_BROWSER_PLACEMENT` | `overlay` | The surface floats over your buffer. `windowed` gives it a window in nvim's layout. |
| `anchor` | none | `VIEW_UI_SURFACES_BROWSER_ANCHOR` | `center` | The edge it opens at (overlay: center; windowed: left, right, top or bottom, default right). |
| `size` | none | `VIEW_UI_SURFACES_BROWSER_SIZE` | `70` | Percent of the terminal in each direction while floating and along the anchor's axis while windowed. The default is 70 floating and 50 windowed. |

## [engine]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `nvim_bin` | `--nvim-bin` | `VIEW_ENGINE_NVIM_BIN` | `bundled` | view runs the pinned nvim beside its own binary, or the nvim on the PATH in a build that ships none. An absolute path runs that editor. |
| `appname` | `--appname` | `VIEW_ENGINE_APPNAME` | the profile `NVIM_APPNAME` names, else nvim's own; read from the environment | The editor runs under whatever `NVIM_APPNAME` names in the environment, and under nvim's own profile when nothing does. |
| `single_grid` | `--single-grid` | `VIEW_ENGINE_SINGLE_GRID` | `false` | view draws each nvim window itself. `true` has nvim draw one grid, the fallback for a plugin that misbehaves under the multigrid protocol. |
| `detachable` | `--detachable` | `VIEW_ENGINE_DETACHABLE` | `false` | The editor ends when view does. `true` keeps it running after a detach or a closed terminal. |

## [native]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `picker` | none | `VIEW_NATIVE_PICKER` | `true` | view draws the picker. `false` hands it back to your own plugin. |
| `tree` | none | `VIEW_NATIVE_TREE` | `true` | view draws the file tree. `false` hands it back to your own plugin. |
| `statusline` | none | `VIEW_NATIVE_STATUSLINE` | `true` | view draws the status line. `false` hands it back to your own plugin. |
| `notifications` | none | `VIEW_NATIVE_NOTIFICATIONS` | `true` | view draws messages and toasts. `false` hands the message area back to nvim and your plugins. |
| `palette` | none | `VIEW_NATIVE_PALETTE` | `true` | view draws the command line and its completion popup. `false` hands the `:` line back to nvim. |
| `tabline` | none | `VIEW_NATIVE_TABLINE` | on under tiles panes, off under nvim panes; follows `ui.panes` | view draws the top pill when panes are tiles. A value written here wins under either panes setting. |
| `tabline_shows` | none | `VIEW_NATIVE_TABLINE_SHOWS` | `tabs` | The pill names your tabpages. `buffers` names your open files while one tabpage is open. |

## [keys]

A key that runs a `:View` form is named by the form's two words joined by
`_`. An empty value unbinds the key, and the `:View` form still runs the
action.

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `sidebar_wider` | none | `VIEW_KEYS_SIDEBAR_WIDER` | `<S-Right>, <C-w>>` | Two keys widen the focused sidebar. Takes one key or a list. |
| `sidebar_narrower` | none | `VIEW_KEYS_SIDEBAR_NARROWER` | `<S-Left>, <C-w><lt>` | Two keys narrow the focused sidebar. Takes one key or a list. |
| `composer_newline` | none | `VIEW_KEYS_COMPOSER_NEWLINE` | `<S-CR>, <M-CR>` | Two keys break a line in the agent composer. `<M-CR>` works everywhere, `<S-CR>` under the kitty keyboard protocol. |
| `window_resize_mode` | none | `VIEW_KEYS_WINDOW_RESIZE_MODE` | `<C-w>m` | The key that enters resize mode. Takes one key or a list. |
| `picker_files` | none | `VIEW_KEYS_PICKER_FILES` | `<leader>ff` | Runs `:View picker files`. |
| `picker_buffers` | none | `VIEW_KEYS_PICKER_BUFFERS` | `<leader>fb` | Runs `:View picker buffers`. |
| `picker_grep` | none | `VIEW_KEYS_PICKER_GREP` | `<leader>fg` | Runs `:View picker grep`. |
| `tree_toggle` | none | `VIEW_KEYS_TREE_TOGGLE` | `<leader>e` | Runs `:View tree toggle`. |
| `notifications_history` | none | `VIEW_KEYS_NOTIFICATIONS_HISTORY` | `<leader>fm` | Runs `:View notifications history`. |
| `notifications_pause` | none | `VIEW_KEYS_NOTIFICATIONS_PAUSE` | `<leader>fp` | Runs `:View notifications pause`. |
| `ai_toggle` | none | `VIEW_KEYS_AI_TOGGLE` | `<leader>ai` | Runs `:View ai toggle`. |
| `ai_new` | none | `VIEW_KEYS_AI_NEW` | `<leader>an` | Runs `:View ai new`. |
| `ai_agents` | none | `VIEW_KEYS_AI_AGENTS` | `<leader>aa` | Runs `:View ai agents`. |
| `ai_end` | none | `VIEW_KEYS_AI_END` | `<leader>ax` | Runs `:View ai end`. |
| `palette_open` | none | `VIEW_KEYS_PALETTE_OPEN` | `<leader><leader>` | Runs `:View palette open`. |
| `ui_gaps` | none | `VIEW_KEYS_UI_GAPS` | `<leader>ug` | Runs `:View ui gaps`. |
| `ui_cycle_surfaces` | none | `VIEW_KEYS_UI_CYCLE_SURFACES` | `<leader>uw` | Runs `:View ui cycle_surfaces`. |
| `window_new` | none | `VIEW_KEYS_WINDOW_NEW` | `<leader>wn` | Runs `:View window new`. |
| `window_zoom` | none | `VIEW_KEYS_WINDOW_ZOOM` | `<leader>wz` | Runs `:View window zoom`. |
| `window_fit` | none | `VIEW_KEYS_WINDOW_FIT` | `<leader>wf` | Runs `:View window fit`. |
| `window_flip` | none | `VIEW_KEYS_WINDOW_FLIP` | `<leader>ws` | Runs `:View window flip`. |
| `window_float` | none | `VIEW_KEYS_WINDOW_FLOAT` | `<leader>uf` | Runs `:View window float`. |
| `notifications_dismiss` | none | `VIEW_KEYS_NOTIFICATIONS_DISMISS` | `<leader>fd` | Runs `:View notifications dismiss`. |
| `window_to_tabpage_1` | none | `VIEW_KEYS_WINDOW_TO_TABPAGE_1` | `<leader>w1` | Runs `:View window to_tabpage_1`. |
| `window_to_tabpage_2` | none | `VIEW_KEYS_WINDOW_TO_TABPAGE_2` | `<leader>w2` | Runs `:View window to_tabpage_2`. |
| `window_to_tabpage_3` | none | `VIEW_KEYS_WINDOW_TO_TABPAGE_3` | `<leader>w3` | Runs `:View window to_tabpage_3`. |
| `window_to_tabpage_4` | none | `VIEW_KEYS_WINDOW_TO_TABPAGE_4` | `<leader>w4` | Runs `:View window to_tabpage_4`. |
| `window_to_tabpage_5` | none | `VIEW_KEYS_WINDOW_TO_TABPAGE_5` | `<leader>w5` | Runs `:View window to_tabpage_5`. |
| `window_to_tabpage_6` | none | `VIEW_KEYS_WINDOW_TO_TABPAGE_6` | `<leader>w6` | Runs `:View window to_tabpage_6`. |
| `window_to_tabpage_7` | none | `VIEW_KEYS_WINDOW_TO_TABPAGE_7` | `<leader>w7` | Runs `:View window to_tabpage_7`. |
| `window_to_tabpage_8` | none | `VIEW_KEYS_WINDOW_TO_TABPAGE_8` | `<leader>w8` | Runs `:View window to_tabpage_8`. |
| `window_to_tabpage_9` | none | `VIEW_KEYS_WINDOW_TO_TABPAGE_9` | `<leader>w9` | Runs `:View window to_tabpage_9`. |
| `keys_log` | none | `VIEW_KEYS_KEYS_LOG` | `<leader>fk` | Runs `:View keys log`. |
| `dvr_scrub` | none | `VIEW_KEYS_DVR_SCRUB` | `<leader>fv` | Runs `:View dvr scrub`. Works while `dvr.enabled` is on. |
| `review_accept` | none | `VIEW_KEYS_REVIEW_ACCEPT` | `<leader>ha` | Runs `:View review accept` on a buffer showing a proposed change. |
| `review_accept_all` | none | `VIEW_KEYS_REVIEW_ACCEPT_ALL` | `<leader>hA` | Runs `:View review accept_all` on a buffer showing a proposed change. |
| `review_reject` | none | `VIEW_KEYS_REVIEW_REJECT` | `<leader>hx` | Runs `:View review reject` on a buffer showing a proposed change. |
| `review_rediff` | none | `VIEW_KEYS_REVIEW_REDIFF` | `<leader>hR` | Runs `:View review rediff` on a buffer showing a proposed change. |
| `review_leave` | none | `VIEW_KEYS_REVIEW_LEAVE` | `<leader>hq` | Runs `:View review leave` on a buffer showing a proposed change. |
| `review_next` | none | `VIEW_KEYS_REVIEW_NEXT` | `]c` | Runs `:View review next` on a buffer showing a proposed change. |
| `review_prev` | none | `VIEW_KEYS_REVIEW_PREV` | `[c` | Runs `:View review prev` on a buffer showing a proposed change. |
| `profile` | none | `VIEW_KEYS_PROFILE` | desktop on a bare tty, desktop over ssh once the terminal reports the kitty keyboard protocol, editor on a GUI desktop, macOS or Windows; read from the environment | view picks the desktop or editor key set from the session. Values: `auto`, `desktop`, `editor`. |
| `desktop_modifier` | none | `VIEW_KEYS_DESKTOP_MODIFIER` | super where the terminal speaks the kitty keyboard protocol, alt elsewhere; read from the terminal's answer | view picks super or alt from the terminal's keyboard support. Values: `auto`, `super`, `alt`. |

## [keys.desktop]

These chords are bound only when `keys.profile` resolves to `desktop`. Under
`editor` none is bound. A value you write for a chord is bound as written,
whichever modifier is in use, and view does not respell it. An empty value
unbinds the chord.

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `window_focus_left` | none | `VIEW_KEYS_DESKTOP_WINDOW_FOCUS_LEFT` | `<D-Left>` with super, `<M-Left>` with alt | Sends `<C-w>h` to nvim. |
| `window_focus_right` | none | `VIEW_KEYS_DESKTOP_WINDOW_FOCUS_RIGHT` | `<D-Right>` with super, `<M-Right>` with alt | Sends `<C-w>l` to nvim. |
| `window_focus_up` | none | `VIEW_KEYS_DESKTOP_WINDOW_FOCUS_UP` | `<D-Up>` with super, `<M-Up>` with alt | Sends `<C-w>k` to nvim. |
| `window_focus_down` | none | `VIEW_KEYS_DESKTOP_WINDOW_FOCUS_DOWN` | `<D-Down>` with super, `<M-Down>` with alt | Sends `<C-w>j` to nvim. |
| `window_move_left` | none | `VIEW_KEYS_DESKTOP_WINDOW_MOVE_LEFT` | `<S-D-Left>` with super, `<S-M-Left>` with alt | Sends `<C-w>H` to nvim. |
| `window_move_right` | none | `VIEW_KEYS_DESKTOP_WINDOW_MOVE_RIGHT` | `<S-D-Right>` with super, `<S-M-Right>` with alt | Sends `<C-w>L` to nvim. |
| `window_move_up` | none | `VIEW_KEYS_DESKTOP_WINDOW_MOVE_UP` | `<S-D-Up>` with super, `<S-M-Up>` with alt | Sends `<C-w>K` to nvim. |
| `window_move_down` | none | `VIEW_KEYS_DESKTOP_WINDOW_MOVE_DOWN` | `<S-D-Down>` with super, `<S-M-Down>` with alt | Sends `<C-w>J` to nvim. |
| `window_close` | none | `VIEW_KEYS_DESKTOP_WINDOW_CLOSE` | `<D-w>` with super, `<M-w>` with alt | Sends `<C-w>c` to nvim. |
| `window_close_alt` | none | `VIEW_KEYS_DESKTOP_WINDOW_CLOSE_ALT` | `<D-q>` with super, `<M-q>` with alt | Sends `<C-w>c` to nvim. |
| `window_new` | none | `VIEW_KEYS_DESKTOP_WINDOW_NEW` | `<D-CR>` with super, `<M-CR>` with alt | Runs `:View window new`. |
| `window_zoom` | none | `VIEW_KEYS_DESKTOP_WINDOW_ZOOM` | `<D-f>` with super, `<M-f>` with alt | Runs `:View window zoom`. |
| `window_full_width` | none | `VIEW_KEYS_DESKTOP_WINDOW_FULL_WIDTH` | `<M-D-f>` with super, `<C-M-f>` with alt | Sends `<C-w>\|` to nvim. |
| `window_fit` | none | `VIEW_KEYS_DESKTOP_WINDOW_FIT` | `<D-Home>` with super, `<M-Home>` with alt | Runs `:View window fit`. |
| `window_flip` | none | `VIEW_KEYS_DESKTOP_WINDOW_FLIP` | `<D-j>` with super, `<M-j>` with alt | Runs `:View window flip`. |
| `window_float` | none | `VIEW_KEYS_DESKTOP_WINDOW_FLOAT` | `<D-t>` with super, `<M-t>` with alt | Runs `:View window float`. |
| `palette_open` | none | `VIEW_KEYS_DESKTOP_PALETTE_OPEN` | `<D-Space>` with super, `<M-Space>` with alt | Runs `:View palette open`. |
| `picker_files` | none | `VIEW_KEYS_DESKTOP_PICKER_FILES` | `<M-D-Space>` with super, `<C-M-Space>` with alt | Runs `:View picker files`. |
| `tree_toggle` | none | `VIEW_KEYS_DESKTOP_TREE_TOGGLE` | `<S-D-f>` with super, `<M-F>` with alt | Runs `:View tree toggle`. |
| `window_tabpage_1` | none | `VIEW_KEYS_DESKTOP_WINDOW_TABPAGE_1` | `<D-1>` with super, `<M-1>` with alt | Sends `1gt` to nvim. |
| `window_tabpage_2` | none | `VIEW_KEYS_DESKTOP_WINDOW_TABPAGE_2` | `<D-2>` with super, `<M-2>` with alt | Sends `2gt` to nvim. |
| `window_tabpage_3` | none | `VIEW_KEYS_DESKTOP_WINDOW_TABPAGE_3` | `<D-3>` with super, `<M-3>` with alt | Sends `3gt` to nvim. |
| `window_tabpage_4` | none | `VIEW_KEYS_DESKTOP_WINDOW_TABPAGE_4` | `<D-4>` with super, `<M-4>` with alt | Sends `4gt` to nvim. |
| `window_tabpage_5` | none | `VIEW_KEYS_DESKTOP_WINDOW_TABPAGE_5` | `<D-5>` with super, `<M-5>` with alt | Sends `5gt` to nvim. |
| `window_tabpage_6` | none | `VIEW_KEYS_DESKTOP_WINDOW_TABPAGE_6` | `<D-6>` with super, `<M-6>` with alt | Sends `6gt` to nvim. |
| `window_tabpage_7` | none | `VIEW_KEYS_DESKTOP_WINDOW_TABPAGE_7` | `<D-7>` with super, `<M-7>` with alt | Sends `7gt` to nvim. |
| `window_tabpage_8` | none | `VIEW_KEYS_DESKTOP_WINDOW_TABPAGE_8` | `<D-8>` with super, `<M-8>` with alt | Sends `8gt` to nvim. |
| `window_tabpage_9` | none | `VIEW_KEYS_DESKTOP_WINDOW_TABPAGE_9` | `<D-9>` with super, `<M-9>` with alt | Sends `9gt` to nvim. |
| `window_to_tabpage_1` | none | `VIEW_KEYS_DESKTOP_WINDOW_TO_TABPAGE_1` | `<S-D-1>` with super, `<M-!>` with alt | Runs `:View window to_tabpage_1`. |
| `window_to_tabpage_2` | none | `VIEW_KEYS_DESKTOP_WINDOW_TO_TABPAGE_2` | `<S-D-2>` with super, `<M-@>` with alt | Runs `:View window to_tabpage_2`. |
| `window_to_tabpage_3` | none | `VIEW_KEYS_DESKTOP_WINDOW_TO_TABPAGE_3` | `<S-D-3>` with super, `<M-#>` with alt | Runs `:View window to_tabpage_3`. |
| `window_to_tabpage_4` | none | `VIEW_KEYS_DESKTOP_WINDOW_TO_TABPAGE_4` | `<S-D-4>` with super, `<M-$>` with alt | Runs `:View window to_tabpage_4`. |
| `window_to_tabpage_5` | none | `VIEW_KEYS_DESKTOP_WINDOW_TO_TABPAGE_5` | `<S-D-5>` with super, `<M-%>` with alt | Runs `:View window to_tabpage_5`. |
| `window_to_tabpage_6` | none | `VIEW_KEYS_DESKTOP_WINDOW_TO_TABPAGE_6` | `<S-D-6>` with super, `<M-^>` with alt | Runs `:View window to_tabpage_6`. |
| `window_to_tabpage_7` | none | `VIEW_KEYS_DESKTOP_WINDOW_TO_TABPAGE_7` | `<S-D-7>` with super, `<M-&>` with alt | Runs `:View window to_tabpage_7`. |
| `window_to_tabpage_8` | none | `VIEW_KEYS_DESKTOP_WINDOW_TO_TABPAGE_8` | `<S-D-8>` with super, `<M-*>` with alt | Runs `:View window to_tabpage_8`. |
| `window_to_tabpage_9` | none | `VIEW_KEYS_DESKTOP_WINDOW_TO_TABPAGE_9` | `<S-D-9>` with super, `<M-(>` with alt | Runs `:View window to_tabpage_9`. |
| `window_tabpage_next` | none | `VIEW_KEYS_DESKTOP_WINDOW_TABPAGE_NEXT` | `<D-Tab>` with super, `<M-Tab>` with alt | Sends `gt` to nvim. |
| `window_tabpage_prev` | none | `VIEW_KEYS_DESKTOP_WINDOW_TABPAGE_PREV` | `<S-D-Tab>` with super, `<S-M-Tab>` with alt | Sends `gT` to nvim. |
| `window_narrower` | none | `VIEW_KEYS_DESKTOP_WINDOW_NARROWER` | `<D-->` with super, `<M-->` with alt | Sends `<C-w><lt>` to nvim. |
| `window_wider` | none | `VIEW_KEYS_DESKTOP_WINDOW_WIDER` | `<D-=>` with super, `<M-=>` with alt | Sends `<C-w>>` to nvim. |
| `window_shorter` | none | `VIEW_KEYS_DESKTOP_WINDOW_SHORTER` | `<S-D-->` with super, `<M-_>` with alt | Sends `<C-w>-` to nvim. |
| `window_taller` | none | `VIEW_KEYS_DESKTOP_WINDOW_TALLER` | `<S-D-=>` with super, `<M-+>` with alt | Sends `<C-w>+` to nvim. |
| `ui_gaps` | none | `VIEW_KEYS_DESKTOP_UI_GAPS` | `<S-D-BS>` with super, `<C-M-g>` with alt | Runs `:View ui gaps`. |
| `notifications_history` | none | `VIEW_KEYS_DESKTOP_NOTIFICATIONS_HISTORY` | `<S-M-D-,>` with super, `<C-M-n>` with alt | Runs `:View notifications history`. |
| `notifications_dismiss` | none | `VIEW_KEYS_DESKTOP_NOTIFICATIONS_DISMISS` | `<D-,>` with super, `<M-,>` with alt | Runs `:View notifications dismiss`. |
| `ai_toggle` | none | `VIEW_KEYS_DESKTOP_AI_TOGGLE` | `<C-S-D-a>` with super, `<C-M-a>` with alt | Runs `:View ai toggle`. |

## [supervision]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `auto_restart` | none | `VIEW_SUPERVISION_AUTO_RESTART` | `true` | view restarts an engine that died. `false` shows the modal and waits for its Restart. |

## [dvr]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `enabled` | none | `VIEW_DVR_ENABLED` | `false` | Nothing is recorded. `true` records painted frames and input for rewind. |
| `max_mb` | none | `VIEW_DVR_MAX_MB` | `64` | The recording holds up to 64 MB, then drops the oldest whole frames. A whole number from 1 to 4096; a value outside it is reported and the layer below answers. |

## [media]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `enabled` | none | `VIEW_MEDIA_ENABLED` | `true` | Audio and video play in the media player. `false` opens them as text. |
| `player` | none | `VIEW_MEDIA_PLAYER` | `mpv` | view runs `mpv`, found on the PATH. A name or a path runs another player. |
| `mode` | none | `VIEW_MEDIA_MODE` | `auto` | Plays in the media player when libmpv is installed and the player is `mpv`, else hands the terminal to the player. Values: `auto`, `pane`, `handoff`. |
| `audio_output` | none | `VIEW_MEDIA_AUDIO_OUTPUT` | `auto` | mpv tries its own order of sound outputs, with PipeWire left out on Linux when no PipeWire server runs. A list in mpv's `--ao` syntax such as `pulse,alsa` names them, and `null` is silence. |

## [image]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `enabled` | none | `VIEW_IMAGE_ENABLED` | `true` | Pictures open in the picture viewer. `false` opens them as text. |

## [browser]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `enabled` | none | `VIEW_BROWSER_ENABLED` | `true` | `:View browser open <address>` opens a page in the browser tile. `false` answers every `:View browser` command with a notice. |
| `binary` | none | `VIEW_BROWSER_BINARY` | the first Chromium-family browser found on the PATH, then the macOS application folders | view searches for a browser when the tile starts. A name or a path runs that one. view does not start a browser as root, and the tile is not available on Windows. |
| `profile` | none | `VIEW_BROWSER_PROFILE` | `ephemeral` | Each tile gets a fresh profile that is removed when it closes. `persistent` keeps one in view's state folder, logins included. |
| `home` | none | `VIEW_BROWSER_HOME` | `about:blank` | The tile opens on a blank page. Takes `http`, `https` or `about:blank`, and a bare host opens over `https`. |

## [ai]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `enabled` | none | `VIEW_AI_ENABLED` | `true` | The agent panel and its client are on. `false` turns them off. |
| `agent` | none | `VIEW_AI_AGENT` | `claude-code` | view speaks to `claude-code`. A command list such as `["mycli", "--acp"]` runs that agent. |
| `fleet` | none | `VIEW_AI_FLEET` | `true` | The agent list and several agents per view are on. `false` runs one agent per view. |

## [ai.review]

| Key | Flag | Variable | Default | Left out |
|---|---|---|---|---|
| `open_target` | none | `VIEW_AI_REVIEW_OPEN_TARGET` | `current` | A proposed change opens in the current window. `split` opens it beside what you were reading. |
