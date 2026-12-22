//! The `--cmd` chunk a late-attaching spawn runs ahead of the user's
//! config: the `VimEnter` hook, the bridge group and the `vim.notify`
//! reading.

use std::time::Duration;

#[cfg(any(doc, windows))]
use super::EngineConfig;
use super::{COMBINED_PARSE_BYTES, SYNC_PARSE_BYTES};

#[cfg(windows)]
mod startup_file;
#[cfg(any(windows, test))]
mod test_binary;

/// The most UTF-16 units Windows takes for one process's whole command
/// line, the NUL that ends it included.
#[cfg(test)]
pub(super) const WINDOWS_LINE_MAX: usize = 32_767;

/// What the loader writes to the editor's standard error, ahead of the
/// file's path and the reason, when it cannot read the startup file. The
/// editor then exits.
pub(super) const STARTUP_FILE_UNREAD: &str = "view: cannot read its startup file";

/// The chunk a late-attaching spawn runs from `--cmd`. With `wait`, the
/// chunk first waits that long for `g:view_channels`, which view sets once it
/// has attached over the server's socket, and quits the server when it is
/// not set by then, before any config or file is loaded.
///
/// The single `--cmd` a late-attaching spawn adds
/// ([`EngineConfig::with_late_attach`]), and everything that has to be in
/// place before the user's `init.lua` is sourced.
///
/// `--headless` removes the barrier that used to guarantee that window:
/// startup no longer waits for `nvim_ui_attach`, so nothing sent over RPC
/// after the spawn is serviced until the config has finished sourcing --
/// measured against the pinned engine, a notify written in the very first
/// burst still ran with `v:vim_did_enter` at 1 and the config's own
/// `:colorscheme` already applied. A `--cmd` runs before any of it, which
/// is why the `VimEnter` hook, the `view_bridge` group and the
/// `vim.notify` reading all ride here rather than over the channel. The
/// `:View` command rides here too, so a `-c` argument and a config that
/// call it find it defined.
///
/// The channel is discovered rather than passed: an `--embed` child's
/// stdio channel exists by the time `--cmd` arguments run, and a spawn has
/// no reply to read a channel id out of yet. `g:view_channels` wins where it
/// is set: a server `:restart` started runs these arguments again once view
/// attaches over its socket, after `REATTACH_CHUNK` named view's channel
/// there, and its stdio channel leads nowhere.
///
/// The two chunks are loaded through `load`, their comment lines and
/// indentation removed, so what runs here is the code
/// [`EngineHandle::register_bridge`](crate::handle::EngineHandle::register_bridge)
/// and
/// [`EngineHandle::read_notify_sink`](crate::handle::EngineHandle::read_notify_sink)
/// send over the channel for a caller that does not spawn this way.
///
/// `g:view` is set for a config that wants to branch on which editor is
/// driving it. Nothing in this workspace reads it; it is a user-facing
/// marker and is set before the config that would read it.
///
/// # The UI that is not there yet
///
/// A plugin decides what to claim while it is setting itself up, and what
/// it asks is `nvim_list_uis()`. On this spawn that list is empty for the
/// whole of startup, and every such plugin therefore decides against a
/// session it is being told does not exist: measured on the pinned engine
/// against the compat suite's cmdline-replacing scenario, the config
/// claims the cmdline, the message area and the popup menu through
/// `vim.ui_attach` and keeps routing them after view's own attach lands,
/// so a `vim.notify` view holds still ends up in that config's own
/// history. A plugin manager reads the same list to decide it is running
/// headless.
///
/// So the list answers for a UI, and the one it answers for is nvim's own
/// terminal UI: the real size, `ext_linegrid` alone, `rgb` as the attach
/// carries it. Startup then configures every plugin exactly as `nvim`
/// itself does -- a config's health check passes silently instead of
/// raising three errors into its own notifier, and nothing drags a
/// markdown float and its `FileType` chain into `init.lua`. What view
/// externalizes is settled afterwards, at the attach, by holding the
/// channels that draw each surface, because a plugin that configured for
/// a plain UI cannot be asked to re-decide when `ext_*` appears
/// mid-session.
///
/// The shim delegates the moment a real UI exists, which makes it correct
/// for the rest of the session rather than only until `VimEnter`, and it is
/// the Lua binding alone -- a vimscript `nvim_list_uis()` still answers for
/// what has attached.
///
/// Every key nvim's own `nvim_list_uis()` reports is spelled out, with the
/// value the terminal UI answers: the three externalizations view has no
/// vocabulary for (`ext_hlstate` and `ext_wildmenu` off, `ext_termcolors`
/// on), the tty flags true, and `term_name` read out of the child's own
/// `$TERM` rather than guessed here, because the child's environment is
/// what a plugin asking would have seen. A missing key is not the same
/// answer as a false one for a plugin that iterates the table or reads
/// `term_name` to decide what its terminal can draw.
///
/// `term_colors` is derived from that same `$TERM` (and `$COLORTERM`)
/// rather than from terminfo: nothing has opened a terminal on this side,
/// and 256-vs-8 is the whole of what a plugin branches on.
///
/// # The attach applied inside `VimEnter`
///
/// The hook answers with a `vim.wait`, and that wait is the difference
/// between one redraw of the settled screen and two. nvim stops draining
/// the channel the moment the reply it is blocked on arrives, so
/// everything written behind that reply -- and everything that arrived in
/// the same read as it -- sits parked on the channel's own queue:
/// measured on the pinned engine against the `user` fixture, the
/// `nvim_ui_attach` view writes while answering this hook is not applied
/// until the loop's first turn after startup, by which time nvim has
/// already drawn the whole screen once for the UI that was not there, and
/// the attach then asks for all of it again. The wait drains that queue
/// here instead, so the attach, the takeover behind it and the colorscheme
/// are in force before the startup does its own drawing, and the frame
/// that drawing produces is the one view paints.
///
/// What the wait costs is spent inside `VimEnter`, and some of it is not
/// view's own: the attach and the takeover run before the rest of startup
/// rather than after it, and the loop turns the wait gives nvim also run
/// whatever else is queued on it -- a callback a plugin armed with
/// `vim.schedule` or `vim.defer_fn` while `init.lua` was sourcing runs
/// here, ahead of every other plugin's `VimEnter`, rather than after
/// startup. `vim.wait` is the only sanctioned way to let nvim service a
/// channel from inside a callback, so that is the price of servicing it.
///
/// The condition reads the `nvim_list_uis` this chunk saved before
/// shimming it, because the shim answers for a UI that has not attached
/// yet and would end the wait on its first check. The 200 ms bound is for
/// the one case that has no attach coming -- a view that died between the
/// reply and the attach -- and it bounds a single startup, not something
/// anything waits on twice. That whole bound is spent inside `VimEnter`
/// when it is spent at all, so the rest of the user's startup waits it
/// out. A spawn that keeps the startup barrier
/// ([`EngineConfig::attaches_late`]) has attached before this hook runs
/// at all, and its wait returns on the first check.
///
/// # The parse the hook runs, before nvim draws
///
/// Where a treesitter highlighter is attached to the current buffer, the
/// callback parses its tree over the lines the window shows, in the hook
/// itself: `LanguageTree:parse(range)` with no callback runs to completion
/// rather than in the slices the asynchronous path schedules, and nvim's
/// own first screen update -- which comes when startup ends, ahead of
/// everything the loop has queued -- then finds a valid tree and draws the
/// file with its colours. Left to that update the parse starts inside it,
/// the highlighter's decoration provider taking its first slice there and
/// scheduling the rest, and the continuations queue behind every plugin
/// the config loads from `UIEnter`, so the colours arrive well after the
/// text they belong to and read as a second paint of a screen that had
/// already settled.
///
/// Running the parse rather than waiting the asynchronous one out, because
/// a wall-clock deadline is the wrong instrument for this race. Inside
/// `vim.wait` nvim services its deferred-event queue, its uv timers and
/// the channel, so the parse's own continuations are queued behind the
/// config's startup work and that work is what spends the deadline. What
/// the wait answers is whether the deadline passed rather than whether the
/// parse finished, because the predicate is only tested between callbacks
/// and a callback that overruns the deadline can be the one the parse
/// completes inside. And it bounds nothing: a callback longer than the
/// deadline runs to its end before the deadline is tested again, so a
/// plugin load queued ahead of the waiter is charged to startup in full.
///
/// The byte limit is on the buffer rather than on the range, because the
/// root region is the whole document whatever the window shows: parsing
/// any range of it parses all of it. A buffer big enough for that to cost
/// more than a frame keeps the asynchronous path, which is the case that
/// path exists for -- but the asynchronous path is not free: on a plugin
/// config it lands the colour behind whatever else `UIEnter` queues, so
/// the limit is not set where the inline parse first crosses a frame. It
/// is set where the inline parse stays well under the delay the
/// asynchronous path costs on a plugin config, priced per KiB by the
/// probe in the change that set it, for rust, lua and typescript alike on
/// the pinned engine with the community parsers installed -- and the
/// readings are in that change's body.
///
/// A grammar whose injection query carries combined injections gets a
/// smaller bound of its own, because that scan is the whole document
/// whatever range is asked (`languagetree.lua`'s `full_scan`) and is paid
/// on top of the root parse the bound above covers. A buffer over the
/// smaller bound keeps the asynchronous path -- the text goes out at once
/// and the colours arrive in slices, which is what bare nvim does with it.
///
/// Only the root's own flag decides that, so a grammar injecting a
/// combined child while carrying none itself -- elixir routing
/// `@moduledoc` into markdown, java its `javadoc` -- rides the byte bound
/// like every other grammar: reading the child names costs a query load
/// each on a path whose whole purpose is to finish inside a frame, and
/// that load raises outright on an injected language whose query files
/// ship without its parser, which is most of them on most machines.
///
/// The buffer and the range are read where this callback runs, which is
/// before every `VimEnter` autocommand the config registers: a dashboard,
/// a split or a session restore that changes the window afterwards is
/// drawn first with the range this parse was given, so the parse buys
/// colours for the lines the hook saw rather than for the ones that frame
/// shows.
///
/// Only where the spawn had no UI before `VimEnter`, which is view's own
/// shape: a spawn that had one (the stdin relay, `nvim -r` recovery, an
/// attach deadline that fired early) gets nvim's own `UIEnter` when
/// `VimEnter` returns, so the event scheduled below would be a second one
/// running every non-`once` handler again. The parse stays under that same
/// guard rather than in a startup shape nothing here has measured.
///
/// # The `UIEnter` this hook fires, and the one it leaves to nvim
///
/// nvim gives a UI applied inside a `vim.wait` no `UIEnter` at all: the
/// event it fires for a UI that attached during startup has already gone
/// by the time `VimEnter` runs, and the one it fires for a UI attaching
/// afterwards needs the loop. So the hook fires that event itself, and
/// only for an attach that landed while this callback was running. A spawn
/// that had attached before the hook ran (the stdin relay, `nvim -r`
/// recovery, an attach deadline that fired ahead of `VimEnter`) gets
/// nvim's own event once `VimEnter` returns, and firing a second one here
/// would run every non-`once` `UIEnter` autocommand twice. The reading
/// that tells the two apart is taken on the callback's first line rather
/// than after the request: nvim answers a request that arrives in its own
/// read while it is blocked here, so an attach can land inside the request
/// as well as inside the wait, and both are attaches nvim fires nothing
/// for.
///
/// `vim.schedule` rather than inline, which is where nvim would have put
/// it: on the loop's next turn, after every other `VimEnter` autocommand
/// has run. A handler registered from a plugin's own `VimEnter`, or from a
/// lazy `config` that runs there, is therefore registered before the event
/// arrives -- a notifier's documented lazy spec installs it at exactly
/// that event, and `view-engine/tests/notify_sink_takeover.rs` reads that
/// notifier back.
///
/// What the event cannot carry is `v:event.chan`: `nvim_exec_autocmds`
/// hands its `data` to the callback as `args.data`, and no API sets
/// `v:event`, so a config reading the channel where `:help UIEnter`
/// documents it reads nothing where nvim's own event gives it a number.
/// `data.chan` is the channel, and is what a config can read here.
///
/// The `stdout_tty` reading is masked for the length of that event,
/// because nvim's own OSC 52 plugin queries the terminal from `UIEnter`
/// whenever it finds a `stdout_tty` UI.
/// [`crate::handle::EngineHandle::claim_stdout_tty`] travels in the same
/// read as the attach and is therefore in force by the time this event
/// fires, where nvim firing it itself would have fired it on a UI that had
/// not claimed the option yet -- and view answers no terminal query, so
/// the plugin's would sit unanswered. Scheduling the event moves it out of
/// `VimEnter` and onto the loop, which is where an unanswered query stops
/// being startup's problem, but it does not answer the query: the mask
/// stays, and what it costs is that a config deciding at this event
/// whether it is on a terminal decides from the masked reading. Anything
/// asking after the event, `SafeState` included, reads the real one.
///
/// # The claim before `VimEnter` returns
///
/// With the attach in, the hook waits up to [`CLAIM_WAIT_MS`] for an
/// attached UI to hold `stdout_tty`. Keys typed while startup ran wait in typeahead,
/// and once `VimEnter` returns nvim's loop reads typeahead ahead of any
/// deferred call, the claim included: a paste among those keys would send
/// its read query to no UI, and nvim's provider would wait out its second
/// and leave a prompt. view writes the claim right behind its attach, so
/// the wait ends on a call already queued.
/// `view-engine/tests/tty_claim_order_live.rs` types the paste while the
/// config sources.
///
/// The config's own `VimEnter` handlers run after the hook, so they read a
/// claimed `stdout_tty`, as they do under nvim's own terminal UI. A query
/// one of them sends through `nvim_ui_send` is dropped by view unless it
/// is OSC 52, and none of nvim's runtime waits on such a reply there.
pub(super) fn late_attach_cmd(width: u16, height: u16, wait: Option<Duration>) -> String {
    let wait = wait.map_or_else(String::new, |wait| {
        format!(
            "if not vim.wait({}, function() \
             return vim.g.view_channels ~= nil end, 5) \
             then vim.cmd('qall!') end\n",
            wait.as_millis()
        )
    });
    format!(
        "lua {}",
        chunk(&width.to_string(), &height.to_string(), &wait)
    )
}

/// Milliseconds the startup hook waits, once the attach is in, for an
/// attached UI to hold `stdout_tty`. Spent whole only by a client that
/// attaches and never claims.
pub(super) const CLAIM_WAIT_MS: u64 = 200;

/// The chunk [`late_attach_cmd`] documents, with `width` and `height`
/// written where the editor's size is read and `wait` as the line that
/// waits for `g:view_channels`, empty for none. Each is Lua text: a number
/// for a chunk that rides the command line, a local's name for the text a
/// startup file holds.
fn chunk(width: &str, height: &str, wait: &str) -> String {
    lean(&whole_chunk(width, height, wait))
}

/// `lua` without its comment lines and its indentation. The startup text is
/// bounded where it travels and parsed by every launch. No chunk in it may
/// hold a long string these two change the meaning of.
fn lean(lua: &str) -> String {
    let mut lean = String::with_capacity(lua.len());
    for line in lua.lines().map(str::trim_start) {
        if !line.starts_with("--") {
            lean.push_str(line);
            lean.push('\n');
        }
    }
    lean
}

/// The text of [`chunk`] as its parts are written.
pub(super) fn whole_chunk(width: &str, height: &str, wait: &str) -> String {
    let vocabulary: Vec<String> = crate::nvim_api::UI_EXT_OPTIONS_MULTIGRID
        .iter()
        .map(|name| format!("'{name}'"))
        .collect();
    let vocabulary = vocabulary.join(", ");
    let swap_copies = super::SWAP_COPIES_CHUNK;
    let bridge = crate::nvim_api::REGISTER_BRIDGE_CHUNK;
    let throttle = crate::nvim_api::FLOAT_SCAN_THROTTLE_MS;
    let notify_sink = crate::nvim_api::NOTIFY_SINK_CHUNK;
    let window_status = crate::nvim_api::REGISTER_WINDOW_STATUS_CHUNK;
    let buffers = crate::nvim_api::REGISTER_BUFFERS_CHUNK;
    let command_chunk = crate::nvim_api::REGISTER_COMMAND_CHUNK;
    let command_entries = crate::nvim_api::command_entries_lua();
    let command = view_core::native::mappings::COMMAND;
    let sync_parse_bytes = SYNC_PARSE_BYTES;
    let combined_parse_bytes = COMBINED_PARSE_BYTES;
    let claim_wait_ms = CLAIM_WAIT_MS;
    format!(
        "vim.o.columns = {width} vim.o.lines = {height}\n\
         vim.g.view = 1\n\
         local sync_parse_bytes = {sync_parse_bytes}\n\
         local combined_parse_bytes = {combined_parse_bytes}\n\
         {wait}local channel = (vim.g.view_channels or {{}})[1]\n\
         if not channel then\n\
         for _, chan in ipairs(vim.api.nvim_list_chans()) do\n\
         if chan.stream == 'stdio' then channel = chan.id end\n\
         end\n\
         end\n\
         local term = vim.env.TERM or ''\n\
         local pending = {{\n\
         chan = channel,\n\
         width = {width},\n\
         height = {height},\n\
         rgb = true,\n\
         override = false,\n\
         stdin_tty = true,\n\
         stdout_tty = true,\n\
         term_name = term,\n\
         term_background = '',\n\
         term_colors = (term:find('256', 1, true) or\n\
         vim.env.COLORTERM) and 256 or 8,\n\
         ext_hlstate = false,\n\
         ext_wildmenu = false,\n\
         ext_termcolors = true,\n\
         }}\n\
         for _, ext in ipairs({{ {vocabulary} }}) do pending[ext] = false end\n\
         pending.ext_linegrid = true\n\
         local attached = vim.api.nvim_list_uis\n\
         local quiet_tty = false\n\
         vim.api.nvim_list_uis = function()\n\
         local uis = attached()\n\
         if #uis > 0 then\n\
         if quiet_tty then\n\
         for _, ui in ipairs(uis) do ui.stdout_tty = false end\n\
         end\n\
         return uis\n\
         end\n\
         return {{ pending }}\n\
         end\n\
         vim.api.nvim_create_autocmd('VimEnter', {{\n\
         once = true,\n\
         callback = function()\n\
         local had_ui = #attached() > 0\n\
         local views = vim.g.view_channels or {{}}\n\
         local asked, failed = pcall(vim.rpcrequest, channel,\n\
         'view_vim_enter', vim.g.mapleader)\n\
         -- a view whose reattach ran before this event skipped its own ask,\n\
         -- and the views left carry on where the first died before it\n\
         for _, chan in ipairs(views) do\n\
         if chan ~= channel then\n\
         asked = pcall(vim.rpcrequest, chan, 'view_vim_enter',\n\
         vim.g.mapleader) or asked\n\
         end\n\
         end\n\
         if not asked then error(failed, 0) end\n\
         vim.wait(200, function() return #attached() > 0 end, 1)\n\
         if #attached() > 0 then\n\
         -- the config's tab line took a row while no UI drew it, and an\n\
         -- attach at the same size leaves the windows as they were\n\
         vim.cmd('noautocmd let &showtabline = &showtabline')\n\
         -- keys typed while startup ran wait in typeahead, which the loop\n\
         -- reads ahead of the claim view sends behind its attach: a paste\n\
         -- among them would query a terminal nobody holds yet\n\
         vim.wait({claim_wait_ms}, function()\n\
         for _, ui in ipairs(attached()) do\n\
         if ui.stdout_tty then return true end\n\
         end\n\
         return false\n\
         end, 1)\n\
         end\n\
         if not had_ui and #attached() > 0 then\n\
         -- in the hook rather than on the loop: nvim's own first screen\n\
         -- update draws this buffer when startup ends, before the loop\n\
         -- drains anything scheduled here. Under its own pcall, as the\n\
         -- dispatch below is: a raise costs the colours, never the event\n\
         pcall(function()\n\
         local buf = vim.api.nvim_get_current_buf()\n\
         -- the buffer flag first: the highlighter sets it when it\n\
         -- attaches, so a startup with no highlighter never loads the\n\
         -- module to ask, and one that has it takes a memo hit\n\
         local h = vim.b[buf].ts_highlight\n\
         and require('vim.treesitter.highlighter').active[buf]\n\
         local bytes = vim.api.nvim_buf_get_offset(buf,\n\
         vim.api.nvim_buf_line_count(buf))\n\
         if h and bytes <= sync_parse_bytes then\n\
         -- the bytes first: every buffer under the smaller bound is\n\
         -- parsed inline whatever it injects\n\
         if bytes > combined_parse_bytes then\n\
         -- the public field, and the root's own query alone: the\n\
         -- highlighter fetched that query to start at all, so this is a\n\
         -- memo hit, and the root's parser is loaded by construction so\n\
         -- the compile behind it cannot raise. A renamed private field\n\
         -- would read nil and run the parse this bound is here to hold\n\
         local q = vim.treesitter.query.get(h.tree:lang(), 'injections')\n\
         if q and q.has_combined_injections then return end\n\
         end\n\
         -- the range the highlighter's own on_start asks for, 0-based:\n\
         -- no callback, so it runs to completion here\n\
         h.tree:parse({{ vim.fn.line('w0') - 1, vim.fn.line('w$') + 1 }})\n\
         end\n\
         end)\n\
         vim.schedule(function()\n\
         quiet_tty = true\n\
         pcall(vim.api.nvim_exec_autocmds, 'UIEnter',\n\
         {{ data = {{ chan = channel }} }})\n\
         quiet_tty = false\n\
         end)\n\
         end\n\
         end,\n\
         }})\n\
         {swap_copies}\n\
         assert(load([==[\n\
         {bridge}\n\
         ]==]))(channel, {throttle})\n\
         assert(load([==[\n\
         {notify_sink}\n\
         ]==]))(channel)\n\
         assert(load([==[\n\
         {window_status}\n\
         ]==]))(channel)\n\
         assert(load([==[\n\
         {buffers}\n\
         ]==]))(channel)\n\
         assert(load([==[\n\
         {command_chunk}\n\
         ]==]))(channel, {command_entries}, '{command}')"
    )
}

/// The text a startup file holds: the chunk [`late_attach_cmd`] documents,
/// reading its size and its wait from the locals `width`, `height` and
/// `wait_ms`, which `loader` declares ahead of it. One text for every
/// launch of a build.
pub(super) fn file_body() -> String {
    chunk(
        "width",
        "height",
        "if wait_ms and not vim.wait(wait_ms, function() \
         return vim.g.view_channels ~= nil end, 5) \
         then vim.cmd('qall!') end\n",
    )
}

/// The `--cmd` argument that reads the startup file at `path` and runs it
/// at `width` by `height` under the chunk name `:lua` gives its own
/// argument. Where the file cannot be read, the argument writes
/// [`STARTUP_FILE_UNREAD`], the path and the reason to standard error and
/// ends the editor with status 1.
///
/// The file is read through `vim.uv`, which takes a path in UTF-8 on every
/// host. The path sits in a long bracket of a level it does not close.
#[cfg(any(windows, test))]
fn loader(path: &str, width: u16, height: u16, wait: Option<Duration>) -> String {
    let mut level = String::from("=");
    while path.contains(&format!("]{level}]")) {
        level.push('=');
    }
    let path = format!("[{level}[{path}]{level}]");
    read_and_run(&path, "", "", width, height, wait)
}

/// The `--cmd` argument a remote spawn carries where its startup chunk
/// travels over standard input: `loader` over the file the far-side
/// reader names in `VIEW_STARTUP_FILE`. The argument unsets the variable,
/// so nothing the editor starts inherits it, and removes the file and its
/// directory once it has read them.
pub(super) fn far_loader(width: u16, height: u16, wait: Option<Duration>) -> String {
    read_and_run(
        "os.getenv('VIEW_STARTUP_FILE') or ''",
        "vim.env.VIEW_STARTUP_FILE = nil ",
        "os.remove(path) os.remove(path:match('^(.*)/') or '') ",
        width,
        height,
        wait,
    )
}

/// The text of `loader` with `path` as the Lua expression naming the
/// file, `forget` run once that path is read and `cleanup` once the file
/// has been read.
fn read_and_run(
    path: &str,
    forget: &str,
    cleanup: &str,
    width: u16,
    height: u16,
    wait: Option<Duration>,
) -> String {
    let wait = wait.map_or_else(|| "nil".into(), |wait| wait.as_millis().to_string());
    format!(
        "lua local path = {path} \
         {forget}local fd, err = vim.uv.fs_open(path, 'r', 0) \
         local body \
         if fd then \
         local stat = vim.uv.fs_fstat(fd) \
         body, err = vim.uv.fs_read(fd, stat and stat.size or 0, 0) \
         vim.uv.fs_close(fd) \
         end \
         {cleanup}if not body or body == '' then \
         io.stderr:write('{STARTUP_FILE_UNREAD} ' .. path .. ': ' .. \
         tostring(err or 'the file is empty') .. '\\n') \
         os.exit(1) \
         end \
         assert(loadstring('local width, height, wait_ms = \
         {width}, {height}, {wait} ' .. body, ':lua'))()"
    )
}

/// The `--cmd` argument a local late-attaching spawn of `cfg` carries on
/// Windows: `loader` over this build's startup file, which holds the
/// chunk [`late_attach_cmd`] would have put on the command line. That chunk
/// alone is longer than the whole command line Windows takes.
///
/// # Errors
///
/// [`startup_file::keep`]'s, and an `InvalidData` naming the file where
/// its path is not Unicode. No launch is attempted without the file.
#[cfg(windows)]
pub(super) fn late_attach_arg(
    cfg: &EngineConfig,
    width: u16,
    height: u16,
    wait: Option<Duration>,
) -> std::io::Result<String> {
    let path = startup_file::keep(cfg, &file_body())?;
    let Some(path) = path.to_str() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "view could not name its startup file {} to the editor: the path is not Unicode",
                path.display()
            ),
        ));
    };
    Ok(loader(path, width, height, wait))
}

/// The length of the command line Windows is handed for `command`, in
/// UTF-16 units: the program always quoted, each argument quoted where it
/// is empty or holds a space or a tab, backslashes doubled ahead of a quote
/// and a quote escaped, all joined on single spaces, as the standard
/// library builds it.
#[cfg(test)]
pub(super) fn windows_line_len(command: &std::process::Command) -> usize {
    let quoted = |arg: &std::ffi::OsStr, always: bool| {
        let arg = arg.to_string_lossy();
        let quote = always || arg.is_empty() || arg.contains([' ', '\t']);
        let mut len = if quote { 2 } else { 0 };
        let mut backslashes = 0;
        for unit in arg.encode_utf16() {
            if unit == u16::from(b'\\') {
                backslashes += 1;
            } else {
                if unit == u16::from(b'"') {
                    len += backslashes + 1;
                }
                backslashes = 0;
            }
            len += 1;
        }
        len + if quote { backslashes } else { 0 }
    };
    quoted(command.get_program(), true)
        + command
            .get_args()
            .map(|arg| 1 + quoted(arg, false))
            .sum::<usize>()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use std::process::{Command, Stdio};
    use std::time::Duration;

    use super::{
        file_body, late_attach_cmd, lean, loader, windows_line_len, STARTUP_FILE_UNREAD,
        WINDOWS_LINE_MAX,
    };
    use crate::nvim_api::native_window::tests::run_lua;
    #[cfg(unix)]
    use crate::process::remote::far_sessions::{far_sessions_line, Op};
    use crate::process::remote::remote_command_line;
    #[cfg(unix)]
    use crate::process::remote::session::far_launch_line;
    use crate::process::socket::EarlyStderr;
    use crate::process::{local_command, EngineConfig, RemoteSpec, SocketDir};

    /// The most bytes Linux takes for one argument (`MAX_ARG_STRLEN`).
    const POSIX_ARG_MAX: usize = 131_072;

    /// A headless editor of the isolated config, listening on `socket`, that
    /// runs `arg` as its one `--cmd` and then quits.
    fn editor_running(socket: Option<&SocketDir>, arg: &str) -> Command {
        let cfg = EngineConfig::isolated();
        let mut command = Command::new(&cfg.nvim_bin);
        if let Some(socket) = socket {
            command.arg("--listen").arg(socket.socket());
        }
        command
            .args(["--headless", "-u", "NONE", "-i", "NONE", "--cmd", arg])
            .arg("+qa!")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (name, value) in cfg.env_plan() {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        command
    }

    /// A directory under the build tree whose name is not ASCII.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = crate::env::isolated_socket_root().join(format!(
            "startup-{name}-\u{fc}\u{f1}\u{ef}-\u{65e5}\u{672c}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// What a launch carries compiles to the code the chunks are written as.
    #[test]
    fn a_chunk_without_its_comments_is_the_same_code() {
        let copies = crate::process::SWAP_COPIES_CHUNK;
        let inner = |text: &str| {
            let (_, text) = text.split_once("[=[\n").unwrap();
            text.split_once("]=]").unwrap().0.to_owned()
        };
        let chunks = [
            crate::nvim_api::REGISTER_BRIDGE_CHUNK,
            crate::nvim_api::NOTIFY_SINK_CHUNK,
            crate::nvim_api::REGISTER_WINDOW_STATUS_CHUNK,
            crate::nvim_api::REGISTER_BUFFERS_CHUNK,
            crate::nvim_api::REGISTER_COMMAND_CHUNK,
            &inner(copies),
        ];
        let sent = file_body();
        assert!(sent.contains(&lean(copies)));
        for chunk in chunks {
            assert!(sent.contains(lean(chunk).trim_end()), "{chunk}");
            let same = run_lua(&format!(
                "local code = function(text)\n\
                 return string.dump(assert(loadstring(text, 'chunk')), 'sd')\n\
                 end\n\
                 io.write(tostring(code([==[\n{chunk}\n]==])\n\
                 == code([==[\n{}\n]==])))",
                lean(chunk)
            ));
            assert_eq!(same, "true", "{chunk}");
        }
    }

    /// The loader reads a file whose path is not ASCII and runs it under
    /// the chunk name of an inline `:lua`, with the size and the wait it
    /// names as the locals the file's text reads.
    #[test]
    fn the_loader_runs_a_startup_file_under_a_path_that_is_not_ascii() {
        let dir = scratch("read");
        let file = dir.join("body ]=] ]==].lua");
        std::fs::write(
            &file,
            "io.stdout:write(width, ' ', height, ' ', tostring(wait_ms), ' ',\n\
             debug.getinfo(1, 'S').source, ' ',\n\
             debug.getinfo(1, 'l').currentline)",
        )
        .unwrap();
        let wait = Some(Duration::from_millis(1500));
        let socket = SocketDir::isolated();
        let ran = |wait| {
            let out = editor_running(
                socket.as_ref(),
                &loader(file.to_str().unwrap(), 120, 40, wait),
            )
            .output()
            .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        assert_eq!(ran(wait), "120 40 1500 :lua 3");
        assert_eq!(ran(None), "120 40 nil :lua 3");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The text a startup file holds starts the editor as the chunk on a
    /// command line does: the size is set and the hook is in place.
    #[test]
    fn the_startup_file_text_sets_the_size_the_loader_names() {
        let dir = scratch("body");
        let file = dir.join("startup.lua");
        std::fs::write(
            &file,
            format!(
                "vim.rpcrequest = function() end \
                 vim.rpcnotify = function() end \
                 vim.g.view_channels = {{ 1 }} {}\n\
                 io.stdout:write(vim.o.columns, ' ', vim.o.lines, ' ',\n\
                 vim.g.view, ' ', vim.fn.exists(':View'))",
                file_body()
            ),
        )
        .unwrap();
        let socket = SocketDir::isolated();
        let out = editor_running(
            socket.as_ref(),
            &loader(file.to_str().unwrap(), 132, 43, None),
        )
        .output()
        .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "132 43 1 2",
            "{out:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An editor whose startup file is gone, or empty, stops with status 1
    /// and says so on its standard error, and the spawn's own reading of
    /// that standard error is an error naming view, the file and the
    /// reason.
    #[test]
    fn an_editor_that_cannot_read_its_startup_file_stops_and_says_which() {
        let dir = scratch("gone");
        let gone = dir.join("gone.lua");
        let empty = dir.join("empty.lua");
        std::fs::write(&empty, "").unwrap();
        for file in [&gone, &empty] {
            let path = file.to_str().unwrap();
            let socket = SocketDir::isolated();
            let mut child = editor_running(socket.as_ref(), &loader(path, 80, 24, None))
                .spawn()
                .unwrap();
            let stderr = EarlyStderr::read(child.stderr.take().unwrap()).unwrap();
            let read = crate::process::wait_for_exit(&mut child, Duration::from_secs(20));
            assert_eq!(
                read.unwrap().and_then(|status| status.code()),
                Some(1),
                "{path}"
            );
            let (said, retry) = stderr.exited_at_start(&mut child).unwrap();
            let said = said.to_string();
            assert!(!retry, "another address does not bring the file back");
            assert!(
                said.starts_with(&format!(
                    "the editor exited at start: {STARTUP_FILE_UNREAD} {path}: "
                )) && said.len() > path.len() + 70,
                "{said}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Every local launch: a plain late attach, one listening in a socket
    /// directory, and a session's server.
    fn local_launches() -> Vec<(&'static str, Command)> {
        let late = || EngineConfig::isolated().with_late_attach(500, 200);
        let socket = SocketDir::isolated();
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut launches = vec![
            ("late attach", local_command(&late(), None).unwrap()),
            (
                "late attach, listening",
                local_command(&late(), socket.as_ref()).unwrap(),
            ),
        ];
        #[cfg(unix)]
        {
            let dir = view_test_support::ScratchDir::for_sockets("startup-len").unwrap();
            let slot = crate::sessions::allocate_in(dir.path(), "notes").unwrap();
            launches.push((
                "session",
                local_command(&late().with_session(slot), None).unwrap(),
            ));
        }
        launches
    }

    /// The command line of a launch from Windows: `command` itself there,
    /// and elsewhere `command` with its inline chunk replaced by the loader
    /// over a path as long as Windows lets a file's be.
    fn as_from_windows(command: &Command) -> Command {
        let mut line = Command::new(command.get_program());
        for arg in command.get_args() {
            let text = arg.to_string_lossy();
            if cfg!(not(windows)) && text.starts_with("lua vim.o.columns = ") {
                let wait = text
                    .contains("if not vim.wait(")
                    .then_some(Duration::from_secs(600));
                let path = format!("C:\\{}.lua", "x".repeat(253));
                line.arg(loader(&path, u16::MAX, u16::MAX, wait));
            } else {
                line.arg(arg);
            }
        }
        line
    }

    /// Windows refuses a command line over 32,767 UTF-16 units, the
    /// editor's path and the caller's own arguments included. What view
    /// adds to a local launch stays under a quarter of that, so a loader
    /// or an argument that grows fails here, on every host.
    #[test]
    fn a_local_launch_from_windows_fits_its_command_line_with_room() {
        for (name, command) in local_launches() {
            let line = as_from_windows(&command);
            let chunks = line
                .get_args()
                .filter(|arg| arg.to_string_lossy().contains("vim.uv.fs_open"))
                .count();
            assert_eq!(chunks, 1, "{name}: no loader on the line");
            let len = windows_line_len(&line);
            assert!(
                len <= WINDOWS_LINE_MAX / 4,
                "{name}: a command line of {len} UTF-16 units, against Windows' {WINDOWS_LINE_MAX}"
            );
        }
    }

    /// The program is always quoted and an argument only where it has to
    /// be, with a quote escaped and the backslashes ahead of one doubled.
    #[test]
    fn a_windows_line_is_counted_as_the_standard_library_writes_it() {
        let mut command = Command::new("tool");
        // "tool"
        assert_eq!(windows_line_len(&command), 6);
        // "tool" --embed
        command.arg("--embed");
        assert_eq!(windows_line_len(&command), 14);
        // + ` "a b"`, ` ""`, ` a\b`, ` a\\\"b` and ` "a b\\"`
        command.args(["a b", "", "a\\b", "a\\\"b", "a b\\"]);
        assert_eq!(windows_line_len(&command), 14 + 6 + 3 + 4 + 7 + 8);
    }

    /// Every launch through `ssh`: a remote editor with and without the far
    /// socket script, a far session's server, and the far list and stop.
    fn remote_launches() -> Vec<(&'static str, std::ffi::OsString)> {
        let remote = RemoteSpec::new("host");
        let cfg = EngineConfig::isolated()
            .with_remote(remote.clone())
            .with_late_attach(500, 200);
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut launches = vec![
            ("remote", remote_command_line(&remote, &cfg, true).unwrap()),
            (
                "remote, default address",
                remote_command_line(&remote, &cfg, false).unwrap(),
            ),
        ];
        #[cfg(unix)]
        {
            let within = Duration::from_secs(5);
            let stop = Op::Stop {
                name: "notes",
                force: true,
            };
            launches.extend([
                (
                    "far session",
                    far_launch_line(&remote, &cfg, "base", "hint").unwrap(),
                ),
                (
                    "far list",
                    far_sessions_line(&cfg, &remote, Op::List, within).unwrap(),
                ),
                (
                    "far stop",
                    far_sessions_line(&cfg, &remote, stop, within).unwrap(),
                ),
            ]);
        }
        launches
    }

    /// A far launch is one argument to `ssh` here and one to the far shell,
    /// and Linux refuses a single argument over 131,072 bytes. The line view
    /// builds stays under half of that, so a chunk added to the startup
    /// text fails here before it fails a launch.
    #[test]
    fn a_far_launch_fits_one_posix_argument_with_room() {
        for (name, line) in remote_launches() {
            let len = line.as_encoded_bytes().len();
            assert!(
                len <= POSIX_ARG_MAX / 2,
                "{name}: a command of {len} bytes, against Linux's {POSIX_ARG_MAX} for one argument"
            );
        }
    }

    /// A remote editor's `ssh` command line from Windows, with the socket
    /// script and without it, carries no startup chunk and stays under a
    /// quarter of what Windows takes, on every host.
    #[test]
    fn a_remote_launch_from_windows_fits_its_command_line_with_room() {
        let remote = RemoteSpec::new("host").with_startup_over_stdin(true);
        let cfg = EngineConfig::isolated()
            .with_remote(remote.clone())
            .with_late_attach(500, 200);
        for place in [true, false] {
            let command = crate::process::remote::remote_command(&remote, &cfg, place).unwrap();
            let len = windows_line_len(&command);
            assert!(
                len <= WINDOWS_LINE_MAX / 4,
                "place {place}: a command line of {len} UTF-16 units, against Windows' {WINDOWS_LINE_MAX}"
            );
            let line = command.get_args().last().unwrap().to_string_lossy();
            assert!(!line.contains("vim.o.columns"), "the chunk rode the line");
        }
    }

    /// Runs the startup chunk with `g:view_channels` at `{ 1, 2 }` and fires
    /// `VimEnter`, with every `rpcrequest` logged and a request to a channel
    /// in `raising` raising `gone <channel>`. Answers the error the event
    /// raised, empty where it raised none, then the requests made,
    /// comma-joined after a `|`.
    fn vim_enter(raising: &str) -> String {
        let cmd = late_attach_cmd(80, 24, None);
        let chunk = cmd.strip_prefix("lua ").unwrap_or(&cmd);
        run_lua(&format!(
            "local log, raising = {{}}, {{ {raising} }}\n\
             vim.rpcrequest = function(chan, method)\n\
               log[#log + 1] = chan .. ' ' .. method\n\
               if vim.tbl_contains(raising, chan) then\n\
                 error('gone ' .. chan, 0)\n\
               end\n\
             end\n\
             vim.rpcnotify = function() end\n\
             vim.g.view_channels = {{ 1, 2 }}\n\
             assert(loadstring({chunk:?}))()\n\
             vim.v.errmsg = ''\n\
             vim.api.nvim_exec_autocmds('VimEnter', {{}})\n\
             io.write(vim.v.errmsg, '|', table.concat(log, ','))"
        ))
    }

    /// A restarted server whose first view died before its `VimEnter` asks
    /// the views left, and raises nothing.
    #[test]
    fn vim_enter_asks_the_views_left_when_the_first_is_gone() {
        assert_eq!(vim_enter("1"), "|1 view_vim_enter,2 view_vim_enter");
    }

    /// Where no view answers, `VimEnter` raises the first view's error.
    #[test]
    fn vim_enter_raises_the_first_error_when_no_view_answers() {
        let out = vim_enter("1, 2");
        let (raised, asked) = out.split_once('|').unwrap_or_default();
        assert!(
            raised.contains("gone 1") && !raised.contains("gone 2"),
            "{out}"
        );
        assert_eq!(asked, "1 view_vim_enter,2 view_vim_enter");
    }
}
