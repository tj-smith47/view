//! view's `g:clipboard` provider.

use super::{EngineError, EngineHandle};
use rmpv::Value;

/// The lua chunk [`EngineHandle::register_clipboard`] runs inside nvim,
/// taking view's channel id as its single vararg. Installs `g:clipboard`
/// (`:help g:clipboard`) so `"+y`/`"+p` route through view's own clipboard
/// worker instead of nvim's auto-detected shell tool. A `g:clipboard` the
/// user set is left alone; one named `view` is replaced.
///
/// The provider picks its channel at each call. With no `g:view_channels`
/// it uses the registering channel, as the only view there is. With a
/// record, a copy goes to every view in it whose channel is still open,
/// and a paste asks the newest of them, so a provider registered by a view
/// that has since left keeps working for the views that remain. A copy or
/// a paste with no open view in the record raises an error.
///
/// `paste` issues a blocking `rpcrequest`: `g:clipboard.paste` must return
/// the lines synchronously (nvim has no async paste-provider hook), so the
/// closure blocks on the same `EngineRequest`/`Effect::Reply` contract
/// `VimEnter` uses (see [`view_core::msg::EngineRequest::ClipboardGet`]).
/// It returns the `[lines, regtype]` pair `view_clipboard_get` answers
/// with -- the pair form, not the bare-list form, is what lets a paste
/// restore a linewise copy's register type instead of nvim defaulting
/// every paste to charwise (`v`); verified against the pinned engine (see
/// `docs/clipboard-provider-wire-capture.md`).
///
/// `copy` also issues a blocking `rpcrequest`, not `rpcnotify`: nvim
/// ignores its return value, but routing it through the same
/// `EngineRequest`/reply contract as `paste` means a copy and a paste that
/// race each other serialize through one channel instead of a notify
/// silently overtaking a request already in flight. `copy`'s second
/// argument is nvim's own `regtype` for the yank (`v`/`V`/blockwise
/// `<C-v>` with an optional trailing width), forwarded verbatim as a
/// fourth positional `rpcrequest` argument so `view_clipboard_set`'s
/// decoder (see `decode_clipboard_set`) can round-trip it back through
/// the system clipboard's trailing-newline convention instead of losing
/// it -- the bug the wire capture doc's `[lines, regtype]` conclusion
/// exists to prevent.
///
/// Both `'+'` and `'*'` are wired, and to the same backend: `copy`/`paste`
/// dicts missing either key error on that register when accessed (verified
/// empirically, see the capture doc above), and arboard exposes one system
/// clipboard with no cross-platform primary-selection equivalent to give
/// `'*'` a distinct backend.
///
/// `cache_enabled = 0`: nvim reads the clipboard freshly at every paste
/// rather than caching between the copy and paste calls, so `"+p` never
/// returns text that was current only when some earlier copy ran.
pub(super) const REGISTER_CLIPBOARD_CHUNK: &str = concat!(
    "local channel = ...\n",
    channel_record_lua!(),
    "\
local clipboard = vim.g.clipboard
if clipboard ~= nil
  and not (type(clipboard) == 'table' and clipboard.name == 'view') then
  return
end
local function copy(register)
  return function(lines, regtype)
    local record = open_views()
    if record == nil then
      vim.rpcrequest(channel, 'view_clipboard_set', register, lines, regtype)
      return
    end
    if #record == 0 then
      error('view: no view is attached to reach the clipboard', 0)
    end
    for _, chan in ipairs(record) do
      pcall(vim.rpcrequest, chan, 'view_clipboard_set', register, lines,
        regtype)
    end
  end
end
local function paste(register)
  return function()
    local record = open_views()
    if record ~= nil and #record == 0 then
      error('view: no view is attached to reach the clipboard', 0)
    end
    local chan = record and record[#record] or channel
    return vim.rpcrequest(chan, 'view_clipboard_get', register)
  end
end
vim.g.clipboard = {
  name = 'view',
  copy = { ['+'] = copy('+'), ['*'] = copy('*') },
  paste = { ['+'] = paste('+'), ['*'] = paste('*') },
  cache_enabled = 0,
}"
);

impl EngineHandle {
    /// Injects view's `g:clipboard` provider (see
    /// `REGISTER_CLIPBOARD_CHUNK`). A `notify`, like `register_bridge`:
    /// this only needs to be *ordered*, never *live before `ui_attach`
    /// returns* -- and in fact cannot be issued that early at all, since the
    /// user's config has not sourced yet at that point. The precedence check
    /// it performs (leave a `g:clipboard` the user set untouched) depends on
    /// exactly the fact that only exists once sourcing is done: whether the
    /// user's config set it.
    ///
    /// `channel_id` is this connection's own id from `nvim_get_api_info`,
    /// needed for the same reason [`register_bridge`](Self::register_bridge)
    /// needs it: the registered closures dispatch back to this connection
    /// by explicit channel number.
    ///
    /// # Errors
    ///
    /// Returns `EngineError::Closed` if the connection's writer thread has
    /// already exited.
    pub fn register_clipboard(&self, channel_id: u64) -> Result<(), EngineError> {
        self.notify(
            "nvim_exec_lua",
            vec![
                Value::from(REGISTER_CLIPBOARD_CHUNK),
                Value::Array(vec![Value::from(channel_id)]),
            ],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::native_window::tests::run_lua;
    use super::REGISTER_CLIPBOARD_CHUNK;

    /// Runs `before`, the chunk for channel 7, then `after`, with channels 3,
    /// 5 and 7 open, and answers every `rpcrequest` made as
    /// `channel method register`, comma-joined. A request to channel 3
    /// raises once it is logged.
    fn requests(before: &str, after: &str) -> String {
        run_lua(&format!(
            "local log = {{}}\n\
             vim.rpcrequest = function(chan, method, register)\n\
               log[#log + 1] = chan .. ' ' .. method .. ' ' .. register\n\
               if chan == 3 then error('gone') end\n\
               return {{ {{}}, 'v' }}\n\
             end\n\
             vim.api.nvim_get_chan_info = function(chan)\n\
               local open = chan == 3 or chan == 5 or chan == 7\n\
               return open and {{ id = chan }} or {{}}\n\
             end\n\
             {before}\n\
             assert(loadstring({REGISTER_CLIPBOARD_CHUNK:?}))(7)\n\
             {after}\n\
             io.write(table.concat(log, ','))"
        ))
    }

    const YANK_AND_PUT: &str = "local clip = vim.g.clipboard\n\
         clip.copy['+']({ 'a' }, 'v')\n\
         clip.paste['+']()";

    #[test]
    fn with_no_record_the_registering_channel_is_asked() {
        assert_eq!(
            requests("", YANK_AND_PUT),
            "7 view_clipboard_set +,7 view_clipboard_get +"
        );
    }

    #[test]
    fn a_copy_goes_to_every_live_view_and_a_paste_asks_the_newest() {
        assert_eq!(
            requests("vim.g.view_channels = { 3, 9, 5 }", YANK_AND_PUT),
            "3 view_clipboard_set +,5 view_clipboard_set +,5 view_clipboard_get +"
        );
    }

    #[test]
    fn a_copy_with_no_open_view_in_the_record_raises() {
        let copy = "local ok, err = pcall(vim.g.clipboard.copy['+'], { 'a' }, 'v')\n\
                    io.write(tostring(ok), ' ', err)";
        assert_eq!(
            requests("vim.g.view_channels = { 9 }", copy),
            "false view: no view is attached to reach the clipboard"
        );
    }

    /// A paste says what a copy says where no view in the record is open,
    /// and asks no channel.
    #[test]
    fn a_paste_with_no_open_view_in_the_record_raises() {
        let paste = "local ok, err = pcall(vim.g.clipboard.paste['+'])\n\
                     io.write(tostring(ok), ' ', err)";
        assert_eq!(
            requests("vim.g.view_channels = { 9 }", paste),
            "false view: no view is attached to reach the clipboard"
        );
    }

    #[test]
    fn a_provider_named_view_is_replaced_and_any_other_kept() {
        let names = "io.write(vim.g.clipboard.name, ' ', \
                     tostring(vim.g.clipboard.copy ~= nil), ' ')";
        assert_eq!(
            requests("vim.g.clipboard = { name = 'view' }", names),
            "view true "
        );
        assert_eq!(
            requests("vim.g.clipboard = { name = 'mine' }", names),
            "mine false "
        );
    }
}
