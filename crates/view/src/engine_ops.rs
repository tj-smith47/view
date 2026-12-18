//! The operation surface the runtime calls the engine through.
//!
//! Factored out of the loop that drives it so the effect-to-call mapping is
//! testable against a recording fake instead of a live nvim connection, and
//! so growing the surface never grows the loop's own file.

use view_core::events::WinHandle;
use view_core::msg::{
    BufferHandle, HunkMark, OpenIn, OptionValue, ReplyToken, ReplyValue, ReviewOpenTarget,
    TakeoverStep, TextEdit, WinSplit,
};
use view_core::native::ai_context::{
    CurrentBufferRead, CursorRead, DiagnosticEntry, QuickfixEntry, SelectionRead,
};
use view_core::native::ext::Ext;
use view_core::native::geometry::NativeSurface;
use view_core::native::mappings::MappingSpec;
use view_engine::handle::{EngineError, EngineHandle};
use view_engine::nvim_api::BufWriteOutcome;

mod rc;

/// The notify surface [`crate::runtime::Executor`] drives, factored out
/// from [`EngineHandle`] so it can be faked. The four `read_*` methods are
/// the one exception to "notify": each is a synchronous, bounded-timeout
/// RPC request (see `EngineHandle::read_current_buffer_text`'s own doc),
/// never fire-and-forget -- callers must issue them only off the loop
/// thread (`crate::ai_context_worker`'s own doc explains why), the same way
/// every other blocking call in this crate stays off it.
pub trait EngineOps {
    /// Forwards one encoded key notation via `nvim_input`.
    fn input(&self, notation: &str) -> Result<(), EngineError>;
    /// Notifies nvim of a terminal resize via `nvim_ui_try_resize`.
    fn try_resize(&self, width: u16, height: u16) -> Result<(), EngineError>;
    /// Asks nvim for one window grid's inner size via
    /// `nvim_ui_try_resize_grid`; `0, 0` clears the request.
    fn try_resize_grid(&self, grid: u64, width: u16, height: u16) -> Result<(), EngineError>;
    /// Streams pasted text via `nvim_paste`.
    fn paste(&self, text: &str) -> Result<(), EngineError>;
    /// Forwards one mouse event via `nvim_input_mouse`.
    fn input_mouse(
        &self,
        button: &str,
        action: &str,
        modifier: &str,
        grid: u64,
        row: u16,
        col: u16,
    ) -> Result<(), EngineError>;
    /// Sets one nvim option and keeps it there for the session, the durable
    /// takeover a superseded plugin cannot undo (see `RpcCall::HoldOption`).
    fn hold_option(&self, name: &str, value: &OptionValue) -> Result<(), EngineError>;
    /// Takes down the hold on one nvim option and puts back the value the
    /// first hold found (see `RpcCall::ReleaseOption`).
    fn release_option(&self, name: &str) -> Result<(), EngineError>;
    /// Sets one window-local nvim option in every window and keeps it
    /// there for every window opened afterwards, reporting whatever each
    /// window was holding (see `RpcCall::HoldWindowOption`).
    fn hold_window_option(&self, name: &str, value: &OptionValue) -> Result<(), EngineError>;
    /// Re-points `vim.notify` at the engine default and keeps it there for
    /// the session, so a plugin's messages cross as `ext_messages` traffic
    /// (see `RpcCall::HoldNotify`).
    fn hold_notify(&self) -> Result<(), EngineError>;
    /// Raises one of view's own notices through whatever `vim.notify` the
    /// session was left with, for a session that handed the messages
    /// surface back (see `RpcCall::Notify`).
    fn raise_notice(&self, text: &str) -> Result<(), EngineError>;
    /// Attaches view as nvim's UI, externalizing exactly `surfaces` (see
    /// `RpcCall::UiAttach`).
    fn ui_attach(
        &self,
        width: u16,
        height: u16,
        surfaces: &[Ext],
        stdin_relay: bool,
    ) -> Result<(), EngineError>;
    /// Answers a request nvim is blocked on.
    fn reply(&self, token: ReplyToken, value: ReplyValue) -> Result<(), EngineError>;
    /// Issues an async `nvim_get_hl(0, {name = "Normal"})` probe tagged
    /// with `generation`; never blocks, and never itself returns the reply
    /// (see `Msg::HlProbeReply`).
    fn probe_default_hl(&self, generation: u64) -> Result<(), EngineError>;
    /// Reads the two syntax groups the accent role resolves from and the
    /// four `Diagnostic*` groups a toast's frame takes its level colour
    /// from (see `Msg::AccentProbeReply`).
    fn probe_accent_hl(&self, generation: u64) -> Result<(), EngineError>;
    /// Issues an async read of what this engine recovered while starting,
    /// tagged `generation`; never blocks, and never itself returns the
    /// reading (see `Msg::SwapRecovered`).
    fn probe_swap_recovery(&self, generation: u64) -> Result<(), EngineError>;
    /// Asks nvim to repaint from scratch and retract the messages it has
    /// shown (see `RpcCall::Redraw`).
    fn redraw(&self) -> Result<(), EngineError>;
    /// Detaches nvim from this connection, leaving the server running (see
    /// `RpcCall::Detach`).
    fn detach(&self) -> Result<(), EngineError>;
    /// Runs nvim's own `:colorscheme name`, reporting a name nvim cannot
    /// find asynchronously rather than here (see `RpcCall::Colorscheme`).
    fn colorscheme(&self, name: &str) -> Result<(), EngineError>;
    /// Declares this UI's stdout a real terminal, starting `ui_send`
    /// delivery (see `RpcCall::ClaimStdoutTty`).
    fn claim_stdout_tty(&self) -> Result<(), EngineError>;
    /// Hands nvim a terminal response sequence as if the host terminal had
    /// sent it, firing `TermResponse` (see
    /// `EngineHandle::ui_term_event`). The channel view's answer to an OSC
    /// 52 read query rides (see `Effect::ClipboardQuery`); never blocks,
    /// and nothing reads a result.
    fn ui_term_event(&self, sequence: &str) -> Result<(), EngineError>;
    /// Registers this session's default keys and the `:View` command in one
    /// chunk; never blocks, and never itself returns the claims (see
    /// `Msg::MappingsClaimed`).
    fn register_mappings(&self, specs: &[MappingSpec], channel_id: u64) -> Result<(), EngineError>;
    /// Runs every step of the takeover in one chunk and asks nvim what it
    /// said while starting; never blocks, and never itself returns either
    /// answer (see `Msg::MappingsClaimed` and `Msg::StartupMessages`).
    fn takeover(&self, steps: &[TakeoverStep]) -> Result<(), EngineError>;
    /// Registers the one `view_bridge` autocmd group carrying every editor
    /// state change view reacts to; never blocks, and never itself returns an
    /// event (see `RpcCall::RegisterBridge`).
    fn register_bridge(&self, channel_id: u64) -> Result<(), EngineError>;
    /// Hands nvim's own edit of a picture or a video to view's open, for
    /// each class turned on; never blocks (see `RpcCall::RegisterOpenHandoff`).
    fn register_open_handoff(&self, image: bool, media: bool) -> Result<(), EngineError>;
    /// Registers the `:View` command and its line report again once view's
    /// holds have armed `armed` lines; never blocks, and never itself
    /// returns the answer (see `RpcCall::RestoreLineReport`).
    fn restore_line_report(&self, armed: u64) -> Result<(), EngineError>;
    /// Injects view's `g:clipboard` provider, conditionally on the user's
    /// own config leaving it unset; never blocks, and never itself answers
    /// a paste or copy request (see `RpcCall::RegisterClipboard`).
    fn register_clipboard(&self, channel_id: u64) -> Result<(), EngineError>;
    /// Enumerates listed, loaded buffers for `Source::Buffers`, tagged
    /// `generation`; never blocks, and never itself returns the list (see
    /// `Msg::PickerBuffers`).
    fn list_buffers(&self, generation: u64) -> Result<(), EngineError>;
    /// Asks for an answer nvim sends once it has run the input sent ahead
    /// of it and every callback that input scheduled, or, for a `settle`,
    /// once the startup's queued callbacks have run and the shown buffers'
    /// language servers have initialized, within the time it carries,
    /// tagged `generation`; never blocks (see `RpcCall::FlushReplay`).
    fn flush_replay(
        &self,
        generation: u64,
        settle: Option<std::time::Duration>,
    ) -> Result<(), EngineError>;
    /// Asks whether nvim is blocked on a prompt while flush `generation`
    /// waits for its callback; never blocks (see `RpcCall::ReplayBlocking`).
    fn replay_blocking(&self, generation: u64) -> Result<(), EngineError>;
    /// Opens a window for `surface`, or enters the one it already has;
    /// never blocks, and never itself returns the handle (see
    /// `Msg::NativeWindowOpened`).
    fn open_native_window(
        &self,
        surface: NativeSurface,
        split: WinSplit,
        size: u16,
        generation: u64,
        enter: bool,
    ) -> Result<(), EngineError>;
    /// Closes a window view opened for a surface of its own.
    fn close_native_window(&self, win: u64) -> Result<(), EngineError>;
    /// Sets a window's width, its height, or both, and has nvim report the
    /// layout back with `generation`.
    fn set_window_size(
        &self,
        generation: u64,
        win: u64,
        width: Option<u16>,
        height: Option<u16>,
    ) -> Result<(), EngineError>;
    /// [`EngineOps::set_window_size`], with the cells the window gains or
    /// gives up spread over the other windows of its row or column in
    /// proportion to their sizes.
    fn spread_window_size(
        &self,
        generation: u64,
        win: u64,
        width: Option<u16>,
        height: Option<u16>,
    ) -> Result<(), EngineError>;
    /// Evens out a tabpage whose zoom ended outside the press, each surface
    /// window set to its size, and has nvim report the layout back with
    /// `generation`.
    fn even_out_zoom(
        &self,
        generation: u64,
        sizes: &[(u64, Option<u16>, Option<u16>)],
    ) -> Result<(), EngineError>;
    /// Zooms the current window, or puts the tabpage's layout back, each
    /// surface window set to its size where the layout is equalized, and
    /// has nvim report the layout back with `generation`.
    fn zoom_window(
        &self,
        generation: u64,
        restore: bool,
        sizes: &[(u64, Option<u16>, Option<u16>)],
    ) -> Result<(), EngineError>;
    /// Drops the layout a zoom around `win` saved.
    fn forget_zoom(&self, win: u64) -> Result<(), EngineError>;
    /// Drops nvim's note of the sizes ahead of a resize to `width` by
    /// `height`.
    fn forget_resize(&self, width: u16, height: u16) -> Result<(), EngineError>;
    /// Moves the cursor back to the window it was in before this one.
    fn focus_previous_window(&self) -> Result<(), EngineError>;
    /// Asks nvim which window its cursor is in once every call ahead of
    /// this one has run, answered as `Msg::WindowLeft`. See
    /// `view_engine::nvim_api::EngineHandle::confirm_window_leave`.
    fn confirm_window_leave(&self, seq: u64) -> Result<(), EngineError>;
    /// Moves a window to a tabpage, splitting the destination along its
    /// longer side and keeping the window's buffer, cursor and scroll
    /// view. See `view_engine::nvim_api::EngineHandle::move_window_to_tabpage`.
    fn move_window_to_tabpage(
        &self,
        win: u64,
        destination: view_core::msg::TabpageDestination,
    ) -> Result<(), EngineError>;
    /// Sizes nvim's current window to the longest line it shows. See
    /// `view_engine::nvim_api::EngineHandle::fit_window`.
    fn fit_window(&self, inset_cols: u16) -> Result<(), EngineError>;
    /// Fits nvim's current window as its entry under `[ui] fit_active` does.
    /// See `view_engine::nvim_api::EngineHandle::fit_entered`.
    fn fit_entered(&self, inset_cols: u16) -> Result<(), EngineError>;
    /// Turns the fit on window entry on or off. See
    /// `view_engine::nvim_api::EngineHandle::set_fit_active`.
    fn set_fit_active(&self, on: bool, inset_cols: u16) -> Result<(), EngineError>;
    /// Resolves the picker preview pane's text for `line_count` lines of
    /// `path` from the 1-based `first_line`, tagged `generation`; never
    /// blocks, and never itself returns the answer (see
    /// `Msg::PickerPreviewReply`). See
    /// `view_engine::nvim_api::EngineHandle::preview_buffer_window`.
    fn preview_buffer_window(
        &self,
        path: &str,
        first_line: u64,
        line_count: u64,
        generation: u64,
    ) -> Result<(), EngineError>;
    /// Reads a withheld float's lines; never blocks, and never itself
    /// returns the answer (see `RpcCall::ReadFloatRows`, `Msg::FloatRows`).
    fn read_float_rows(&self, win: u64) -> Result<(), EngineError>;
    /// Closes one floating window, for a holder's startup complaint
    /// already recorded to the notification history;
    /// fire-and-forget, no reply (see `RpcCall::CloseFloat`).
    fn close_float(&self, win: u64) -> Result<(), EngineError>;
    /// Arms one float scan, for the moment a probe reply names a claiming
    /// plugin; fire-and-forget, no reply (see `RpcCall::ScanFloats`).
    fn scan_floats(&self) -> Result<(), EngineError>;
    /// Takes an `ext_*` surface from the engine, or hands it back, on the
    /// UI this session already attached; fire-and-forget, no reply (see
    /// `RpcCall::SetUiExt`).
    fn set_ui_ext(&self, surface: &str, on: bool) -> Result<(), EngineError>;
    /// Tells nvim view's window gained or lost focus; fire-and-forget, no
    /// reply (see `RpcCall::SetFocus`).
    fn set_focus(&self, gained: bool) -> Result<(), EngineError>;
    /// Switches nvim to a tabpage, for a click on a pill tab;
    /// fire-and-forget, no reply (see `RpcCall::SelectTab`).
    fn select_tab(&self, tab: u64) -> Result<(), EngineError>;
    /// Switches nvim to a buffer, for a click on a pill buffer;
    /// fire-and-forget, no reply (see `RpcCall::SelectBuffer`).
    fn select_buffer(&self, buf: u64) -> Result<(), EngineError>;
    /// Shows the `:View doctor` report in a tab of its own; fire-and-forget,
    /// no reply (see `RpcCall::ShowReport`).
    fn show_report(&self, lines: &[String]) -> Result<(), EngineError>;
    /// Lists `root` on the host the engine runs on; the answer comes back
    /// as `Msg::FarTreeListing` tagged `generation` (see
    /// `RpcCall::ListFarTree`).
    fn list_far_tree(&self, generation: u64, root: &str) -> Result<(), EngineError>;
    /// Reads the git status of `root` on the host the engine runs on; the
    /// answer comes back as `Msg::TreeGitResult` tagged `generation` (see
    /// `RpcCall::FarGitStatus`).
    fn far_git_status(&self, generation: u64, root: &str) -> Result<(), EngineError>;
    /// Creates an empty file at `path` beneath `root` on the host the
    /// engine runs on; the answer comes back as `Msg::TreeCreateFileResult`
    /// tagged `generation` (see `RpcCall::FarCreateFile`).
    fn far_create_file(&self, generation: u64, root: &str, path: &str) -> Result<(), EngineError>;
    /// Deletes the file at `path` beneath `root` on the host the engine
    /// runs on; the answer comes back as `Msg::TreeDeleteFileResult` tagged
    /// `generation` (see `RpcCall::FarDeleteFile`).
    fn far_delete_file(&self, generation: u64, root: &str, path: &str) -> Result<(), EngineError>;
    /// Lists `root` on the host the engine runs on for the picker; the
    /// answer comes back as `Msg::FarPickerFiles` tagged `generation` (see
    /// `RpcCall::ListFarFiles`).
    fn list_far_files(&self, generation: u64, root: &str) -> Result<(), EngineError>;
    /// Searches beneath `root` on the host the engine runs on for
    /// `needle`; the matches come back as `Msg::FarGrepLines` tagged
    /// `generation` (see `RpcCall::FarGrep`).
    fn far_grep(&self, generation: u64, root: &str, needle: &str) -> Result<(), EngineError>;
    /// Reads a window of the file at `path` on the host the engine runs
    /// on; the answer comes back as `Msg::PickerPreviewFile` tagged
    /// `generation` (see `RpcCall::FarPreviewWindow`).
    fn far_preview_window(
        &self,
        generation: u64,
        path: &str,
        first_line: u64,
        line_count: u64,
    ) -> Result<(), EngineError>;
    /// Opens a file or buffer the picker or the tree chose in the window
    /// `how` names, never in one of the `claimed` windows; nvim's answer
    /// comes back as `Msg::PickedOpened` tagged `generation` (see
    /// `RpcCall::OpenPicked`).
    fn open_picked(
        &self,
        target: &view_core::native::picker::Picked,
        how: OpenIn,
        claimed: &[WinHandle],
        generation: u64,
    ) -> Result<(), EngineError>;
    /// Opens the file an agent's question is about with the cursor on
    /// `line`, in the window showing it or where `open_target` names, never
    /// in one of the `claimed` windows; nvim's answer comes back as
    /// `Msg::PickedOpened` tagged `generation` (see `RpcCall::OpenFileAt`).
    fn open_file_at(
        &self,
        path: &str,
        line: Option<u32>,
        open_target: ReviewOpenTarget,
        claimed: &[WinHandle],
        generation: u64,
    ) -> Result<(), EngineError>;
    /// Renames `old_path` to `new_path`, retargeting any open buffer along
    /// with it, tagged `generation`; never blocks, and never itself returns
    /// the answer (see `RpcCall::RenameFile`, `Msg::TreeRenameReply`).
    fn rename_file(
        &self,
        old_path: &str,
        new_path: &str,
        generation: u64,
    ) -> Result<(), EngineError>;
    /// Asks nvim for a new file's name via a blocked `vim.fn.input()`,
    /// tagged `generation`; never blocks, and never itself returns the
    /// answer (see `RpcCall::TreeCreatePrompt`, `Msg::TreeCreatePromptReply`).
    fn tree_create_prompt(&self, generation: u64) -> Result<(), EngineError>;
    /// Asks nvim for a rename target for `old_path`, pre-filled with
    /// `current_name`, tagged `generation`; never blocks, and never itself
    /// returns the answer (see `RpcCall::TreeRenamePrompt`,
    /// `Msg::TreeRenamePromptReply`).
    fn tree_rename_prompt(
        &self,
        old_path: &str,
        current_name: &str,
        generation: u64,
    ) -> Result<(), EngineError>;
    /// Asks nvim to confirm deleting `path`, tagged `generation`; never
    /// blocks, and never itself returns the answer (see
    /// `RpcCall::TreeDeleteConfirm`, `Msg::TreeDeleteConfirmReply`).
    fn tree_delete_confirm(&self, path: &str, generation: u64) -> Result<(), EngineError>;
    /// Applies `edits` to `buf` via `nvim_buf_set_text`, the only path that
    /// ever writes agent-proposed text (see `RpcCall::BufSetText`'s own doc
    /// for the per-hunk undo contract `undojoin` implements). Explicitly
    /// matched in `Executor::run` rather than falling through
    /// `RpcCall`'s `#[non_exhaustive]` catch-all: unlike every other call
    /// here, a silently no-op'd write would drop a buffer edit the user
    /// already accepted, not just skip a read or a prompt.
    fn set_buf_text(
        &self,
        buf: BufferHandle,
        edits: &[TextEdit],
        undojoin: bool,
        expected_changedtick: Option<u64>,
    ) -> Result<BufWriteOutcome, EngineError>;
    /// Subscribes to `buf`'s live edit stream, tagged `generation`; never
    /// blocks, and never itself returns an event (see `RpcCall::BufAttach`,
    /// `Msg::BufTextChanged`).
    fn buf_attach(&self, buf: BufferHandle, generation: u64) -> Result<(), EngineError>;
    /// Unsubscribes from `buf`'s edit stream (see `RpcCall::BufDetach`).
    fn buf_detach(&self, buf: BufferHandle) -> Result<(), EngineError>;
    /// Draws the whole open review inside `buf` -- every open hunk's
    /// deletions, its proposed lines, and the review's buffer-local keys --
    /// taking the cursor there when `focus` asks (see
    /// `RpcCall::ReviewShow`). Fire-and-forget: nothing correlates a reply,
    /// which is what lets the loop emit it on the paint path.
    fn review_show(
        &self,
        buf: BufferHandle,
        marks: &[HunkMark],
        cursor_row: u32,
        focus: bool,
        open_target: ReviewOpenTarget,
        keys: &[String],
    ) -> Result<(), EngineError>;
    /// Takes the review's decoration and its keys back off `buf` (see
    /// `RpcCall::ReviewClear`).
    fn review_clear(&self, buf: BufferHandle, keys: &[String]) -> Result<(), EngineError>;
    /// Fits the review legend drawn in `buf` to each window's width again
    /// (see `RpcCall::ReviewRefit`). Fire-and-forget.
    fn review_refit(&self, buf: BufferHandle) -> Result<(), EngineError>;
    /// Loads `path` into an unlisted hidden buffer (reusing an already-open
    /// one for the same path) and takes a hold on it, tagged `generation`;
    /// never blocks, and answers `Msg::HiddenBufferLoaded` (see
    /// `RpcCall::LoadHidden`).
    ///
    /// A path
    /// [`view_engine::nvim_api::hidden_path_refusal`]
    /// refuses answers `EngineError::UnusablePath` instead, before taking a
    /// hold and before anything reaches the wire -- a refusal of the path,
    /// never a lost connection, which the runtime stands in for with a
    /// buffer-less `Msg::HiddenBufferLoaded`. Every implementation owes
    /// that refusal, fakes included, or the caller cannot be tested against
    /// the contract the real handle enforces.
    ///
    /// The reply also carries the buffer's text over each `[start, end)`
    /// span in `rows`, read at the tick it names.
    fn load_hidden(
        &self,
        path: &str,
        generation: u64,
        rows: &[(u32, u32)],
    ) -> Result<(), EngineError>;
    /// Releases one hold taken by `load_hidden` on `path`; deletes the
    /// hidden buffer only when its hold count reaches zero, and never on a
    /// buffer a window still shows or that still has unsaved edits (see
    /// `RpcCall::ReleaseHidden`).
    fn release_hidden(&self, path: &str) -> Result<(), EngineError>;
    /// Reads `buf`'s text -- optionally only the `limit` lines starting at
    /// 1-based `line` -- to answer an agent's `fs/read_text_file`; never
    /// blocks, and answers `Msg::AiFsReadReply` (see `RpcCall::AiFsRead`).
    ///
    /// The buffer, not the file on disk, is the text: an agent reading a
    /// path the user is editing must see the unsaved edits, which is what
    /// the ACP method's own wording requires.
    fn ai_fs_read(
        &self,
        request_id: u64,
        buf: BufferHandle,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<(), EngineError>;
    /// Replaces `buf`'s text with `lines` and saves it to answer an agent's
    /// `fs/write_text_file`, refusing if `buf` has changed past
    /// `expected_changedtick` (the tick of the agent's last read, when it
    /// read one), has unsaved changes, is read-only, or changed on disk;
    /// never blocks, and answers
    /// `Msg::AiFsWriteReply` (see `RpcCall::AiFsWrite`).
    ///
    /// `eol` carries the one thing a line list cannot: whether the file
    /// ends with a newline, which nvim decides from `endofline` and
    /// `fixendofline` rather than from the lines themselves.
    fn ai_fs_write(
        &self,
        request_id: u64,
        buf: BufferHandle,
        lines: &[String],
        eol: bool,
        expected_changedtick: Option<u64>,
    ) -> Result<(), EngineError>;
    /// Drives nvim's own out-of-band-write disposition for every path in
    /// `paths`; never blocks, and answers `Msg::CheckTimeReply` (see
    /// `RpcCall::Checktime`).
    ///
    /// `force: false` is the out-of-band write watcher's own probe;
    /// `force: true` drives the explicit reload behind the conflict
    /// prompt's "reload, discard local edits" answer (see
    /// `view_engine::nvim_api::EngineHandle::checktime`'s own doc for why
    /// the two are not the same request replayed).
    fn checktime(&self, request_id: u64, paths: &[String], force: bool) -> Result<(), EngineError>;
    /// [`Self::checktime`]'s unforced probe over every buffer a window shows
    /// (see `RpcCall::ChecktimeShown`).
    fn checktime_shown(&self, request_id: u64) -> Result<(), EngineError>;
    /// Reads the current buffer's path and nvim-authoritative text (see
    /// `EngineHandle::read_current_buffer_text`). Synchronous and
    /// bounded-timeout, not fire-and-forget -- see this trait's own doc.
    fn read_current_buffer_text(&self) -> Result<CurrentBufferRead, EngineError>;
    /// Reads the buffer-space cursor and, when one is active, the visual
    /// selection (see `EngineHandle::read_cursor_context`). Synchronous and
    /// bounded-timeout -- see this trait's own doc.
    fn read_cursor_context(&self) -> Result<(CursorRead, Option<SelectionRead>), EngineError>;
    /// Reads every current `vim.diagnostic.get(0)` entry (see
    /// `EngineHandle::read_diagnostic_entries`). Synchronous and
    /// bounded-timeout -- see this trait's own doc.
    fn read_diagnostic_entries(&self) -> Result<Vec<DiagnosticEntry>, EngineError>;
    /// Reads every current `getqflist()` entry (see
    /// `EngineHandle::read_quickfix_entries`). Synchronous and
    /// bounded-timeout -- see this trait's own doc.
    fn read_quickfix_entries(&self) -> Result<Vec<QuickfixEntry>, EngineError>;
}

impl EngineOps for EngineHandle {
    fn input(&self, notation: &str) -> Result<(), EngineError> {
        self.input(notation)
    }
    fn try_resize(&self, width: u16, height: u16) -> Result<(), EngineError> {
        self.try_resize(width, height)
    }
    fn try_resize_grid(&self, grid: u64, width: u16, height: u16) -> Result<(), EngineError> {
        self.try_resize_grid(grid, width, height)
    }
    fn paste(&self, text: &str) -> Result<(), EngineError> {
        self.paste(text)
    }
    fn input_mouse(
        &self,
        button: &str,
        action: &str,
        modifier: &str,
        grid: u64,
        row: u16,
        col: u16,
    ) -> Result<(), EngineError> {
        self.input_mouse(button, action, modifier, grid, row, col)
    }
    fn hold_option(&self, name: &str, value: &OptionValue) -> Result<(), EngineError> {
        self.hold_option(name, value)
    }
    fn release_option(&self, name: &str) -> Result<(), EngineError> {
        self.release_option(name)
    }
    fn hold_window_option(&self, name: &str, value: &OptionValue) -> Result<(), EngineError> {
        self.hold_window_option(name, value)
    }
    fn hold_notify(&self) -> Result<(), EngineError> {
        self.hold_notify()
    }
    fn raise_notice(&self, text: &str) -> Result<(), EngineError> {
        self.raise_notice(text)
    }
    fn ui_attach(
        &self,
        width: u16,
        height: u16,
        surfaces: &[Ext],
        stdin_relay: bool,
    ) -> Result<(), EngineError> {
        let names: Vec<&str> = surfaces.iter().copied().map(Ext::as_str).collect();
        self.ui_attach_notify(width, height, &names, stdin_relay)
    }
    fn reply(&self, token: ReplyToken, value: ReplyValue) -> Result<(), EngineError> {
        self.reply(token, value)
    }
    fn probe_default_hl(&self, generation: u64) -> Result<(), EngineError> {
        self.probe_default_hl(generation)
    }
    fn probe_accent_hl(&self, generation: u64) -> Result<(), EngineError> {
        self.probe_accent_hl(generation)
    }
    fn probe_swap_recovery(&self, generation: u64) -> Result<(), EngineError> {
        self.probe_swap_recovery(generation)
    }
    fn redraw(&self) -> Result<(), EngineError> {
        self.redraw()
    }
    fn detach(&self) -> Result<(), EngineError> {
        self.detach()
    }
    fn colorscheme(&self, name: &str) -> Result<(), EngineError> {
        self.colorscheme(name)
    }
    fn claim_stdout_tty(&self) -> Result<(), EngineError> {
        self.claim_stdout_tty()
    }
    fn ui_term_event(&self, sequence: &str) -> Result<(), EngineError> {
        self.ui_term_event(sequence)
    }
    fn register_mappings(&self, specs: &[MappingSpec], channel_id: u64) -> Result<(), EngineError> {
        self.register_mappings(specs, channel_id)
    }
    fn takeover(&self, steps: &[TakeoverStep]) -> Result<(), EngineError> {
        self.takeover(steps)
    }
    fn register_bridge(&self, channel_id: u64) -> Result<(), EngineError> {
        self.register_bridge(channel_id)
    }
    fn register_open_handoff(&self, image: bool, media: bool) -> Result<(), EngineError> {
        self.register_open_handoff(image, media)
    }
    fn restore_line_report(&self, armed: u64) -> Result<(), EngineError> {
        self.restore_line_report(armed)
    }
    fn register_clipboard(&self, channel_id: u64) -> Result<(), EngineError> {
        self.register_clipboard(channel_id)
    }
    fn list_buffers(&self, generation: u64) -> Result<(), EngineError> {
        self.list_buffers(generation)
    }
    fn flush_replay(
        &self,
        generation: u64,
        settle: Option<std::time::Duration>,
    ) -> Result<(), EngineError> {
        self.flush_replay(generation, settle)
    }
    fn replay_blocking(&self, generation: u64) -> Result<(), EngineError> {
        self.replay_blocking(generation)
    }
    fn open_native_window(
        &self,
        surface: NativeSurface,
        split: WinSplit,
        size: u16,
        generation: u64,
        enter: bool,
    ) -> Result<(), EngineError> {
        self.open_native_window(surface, split, size, generation, enter)
    }
    fn close_native_window(&self, win: u64) -> Result<(), EngineError> {
        self.close_native_window(win)
    }
    fn set_window_size(
        &self,
        generation: u64,
        win: u64,
        width: Option<u16>,
        height: Option<u16>,
    ) -> Result<(), EngineError> {
        self.set_window_size(generation, win, width, height)
    }
    fn spread_window_size(
        &self,
        generation: u64,
        win: u64,
        width: Option<u16>,
        height: Option<u16>,
    ) -> Result<(), EngineError> {
        self.spread_window_size(generation, win, width, height)
    }
    fn even_out_zoom(
        &self,
        generation: u64,
        sizes: &[(u64, Option<u16>, Option<u16>)],
    ) -> Result<(), EngineError> {
        self.even_out_zoom(generation, sizes)
    }
    fn zoom_window(
        &self,
        generation: u64,
        restore: bool,
        sizes: &[(u64, Option<u16>, Option<u16>)],
    ) -> Result<(), EngineError> {
        self.zoom_window(generation, restore, sizes)
    }
    fn forget_zoom(&self, win: u64) -> Result<(), EngineError> {
        self.forget_zoom(win)
    }
    fn forget_resize(&self, width: u16, height: u16) -> Result<(), EngineError> {
        self.forget_resize(width, height)
    }
    fn focus_previous_window(&self) -> Result<(), EngineError> {
        self.focus_previous_window()
    }
    fn confirm_window_leave(&self, seq: u64) -> Result<(), EngineError> {
        self.confirm_window_leave(seq)
    }
    fn move_window_to_tabpage(
        &self,
        win: u64,
        destination: view_core::msg::TabpageDestination,
    ) -> Result<(), EngineError> {
        self.move_window_to_tabpage(win, destination)
    }
    fn fit_window(&self, inset_cols: u16) -> Result<(), EngineError> {
        self.fit_window(inset_cols)
    }
    fn fit_entered(&self, inset_cols: u16) -> Result<(), EngineError> {
        self.fit_entered(inset_cols)
    }
    fn set_fit_active(&self, on: bool, inset_cols: u16) -> Result<(), EngineError> {
        self.set_fit_active(on, inset_cols)
    }
    fn preview_buffer_window(
        &self,
        path: &str,
        first_line: u64,
        line_count: u64,
        generation: u64,
    ) -> Result<(), EngineError> {
        self.preview_buffer_window(path, first_line, line_count, generation)
    }
    fn read_float_rows(&self, win: u64) -> Result<(), EngineError> {
        self.read_float_rows(win)
    }

    fn close_float(&self, win: u64) -> Result<(), EngineError> {
        self.close_float(win)
    }

    fn scan_floats(&self) -> Result<(), EngineError> {
        self.scan_floats()
    }

    fn set_ui_ext(&self, surface: &str, on: bool) -> Result<(), EngineError> {
        self.set_ui_ext(surface, on)
    }

    fn set_focus(&self, gained: bool) -> Result<(), EngineError> {
        self.set_focus(gained)
    }

    fn select_tab(&self, tab: u64) -> Result<(), EngineError> {
        self.select_tab(tab)
    }

    fn select_buffer(&self, buf: u64) -> Result<(), EngineError> {
        self.select_buffer(buf)
    }
    fn show_report(&self, lines: &[String]) -> Result<(), EngineError> {
        self.show_report(lines)
    }
    fn list_far_tree(&self, generation: u64, root: &str) -> Result<(), EngineError> {
        self.list_far_tree(generation, root)
    }
    fn far_git_status(&self, generation: u64, root: &str) -> Result<(), EngineError> {
        self.far_git_status(generation, root)
    }
    fn far_create_file(&self, generation: u64, root: &str, path: &str) -> Result<(), EngineError> {
        self.far_create_file(generation, root, path)
    }
    fn far_delete_file(&self, generation: u64, root: &str, path: &str) -> Result<(), EngineError> {
        self.far_delete_file(generation, root, path)
    }
    fn list_far_files(&self, generation: u64, root: &str) -> Result<(), EngineError> {
        self.list_far_files(generation, root)
    }
    fn far_grep(&self, generation: u64, root: &str, needle: &str) -> Result<(), EngineError> {
        self.far_grep(generation, root, needle)
    }
    fn far_preview_window(
        &self,
        generation: u64,
        path: &str,
        first_line: u64,
        line_count: u64,
    ) -> Result<(), EngineError> {
        self.far_preview_window(generation, path, first_line, line_count)
    }
    fn open_picked(
        &self,
        target: &view_core::native::picker::Picked,
        how: OpenIn,
        claimed: &[WinHandle],
        generation: u64,
    ) -> Result<(), EngineError> {
        self.open_picked(target, how, claimed, generation)
    }
    fn open_file_at(
        &self,
        path: &str,
        line: Option<u32>,
        open_target: ReviewOpenTarget,
        claimed: &[WinHandle],
        generation: u64,
    ) -> Result<(), EngineError> {
        self.open_file_at(path, line, open_target, claimed, generation)
    }
    fn rename_file(
        &self,
        old_path: &str,
        new_path: &str,
        generation: u64,
    ) -> Result<(), EngineError> {
        self.rename_file(old_path, new_path, generation)
    }
    fn tree_create_prompt(&self, generation: u64) -> Result<(), EngineError> {
        self.tree_create_prompt(generation)
    }
    fn tree_rename_prompt(
        &self,
        old_path: &str,
        current_name: &str,
        generation: u64,
    ) -> Result<(), EngineError> {
        self.tree_rename_prompt(old_path, current_name, generation)
    }
    fn tree_delete_confirm(&self, path: &str, generation: u64) -> Result<(), EngineError> {
        self.tree_delete_confirm(path, generation)
    }
    fn set_buf_text(
        &self,
        buf: BufferHandle,
        edits: &[TextEdit],
        undojoin: bool,
        expected_changedtick: Option<u64>,
    ) -> Result<BufWriteOutcome, EngineError> {
        self.set_buf_text(buf, edits, undojoin, expected_changedtick)
    }
    fn buf_attach(&self, buf: BufferHandle, generation: u64) -> Result<(), EngineError> {
        self.buf_attach(buf, generation)
    }
    fn buf_detach(&self, buf: BufferHandle) -> Result<(), EngineError> {
        self.buf_detach(buf)
    }
    fn review_show(
        &self,
        buf: BufferHandle,
        marks: &[HunkMark],
        cursor_row: u32,
        focus: bool,
        open_target: ReviewOpenTarget,
        keys: &[String],
    ) -> Result<(), EngineError> {
        self.review_show(buf, marks, cursor_row, focus, open_target, keys)
    }
    fn review_clear(&self, buf: BufferHandle, keys: &[String]) -> Result<(), EngineError> {
        self.review_clear(buf, keys)
    }
    fn review_refit(&self, buf: BufferHandle) -> Result<(), EngineError> {
        self.review_refit(buf)
    }
    fn load_hidden(
        &self,
        path: &str,
        generation: u64,
        rows: &[(u32, u32)],
    ) -> Result<(), EngineError> {
        self.load_hidden_reading(path, generation, rows)
    }
    fn release_hidden(&self, path: &str) -> Result<(), EngineError> {
        self.release_hidden(path)
    }
    fn ai_fs_read(
        &self,
        request_id: u64,
        buf: BufferHandle,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<(), EngineError> {
        self.ai_fs_read(request_id, buf, line, limit)
    }
    fn ai_fs_write(
        &self,
        request_id: u64,
        buf: BufferHandle,
        lines: &[String],
        eol: bool,
        expected_changedtick: Option<u64>,
    ) -> Result<(), EngineError> {
        self.ai_fs_write(request_id, buf, lines, eol, expected_changedtick)
    }
    fn checktime(&self, request_id: u64, paths: &[String], force: bool) -> Result<(), EngineError> {
        self.checktime(request_id, paths, force)
    }
    fn checktime_shown(&self, request_id: u64) -> Result<(), EngineError> {
        self.checktime_shown(request_id)
    }
    fn read_current_buffer_text(&self) -> Result<CurrentBufferRead, EngineError> {
        self.read_current_buffer_text()
    }
    fn read_cursor_context(&self) -> Result<(CursorRead, Option<SelectionRead>), EngineError> {
        self.read_cursor_context()
    }
    fn read_diagnostic_entries(&self) -> Result<Vec<DiagnosticEntry>, EngineError> {
        self.read_diagnostic_entries()
    }
    fn read_quickfix_entries(&self) -> Result<Vec<QuickfixEntry>, EngineError> {
        self.read_quickfix_entries()
    }
}

// blanket impl over `&T`: lets a test hold a `FakeOps` by reference (so it
// can inspect recorded calls after `Executor::run` moves ownership) the same
// way `Executor::new(engine.handle.clone())` holds an owned `EngineHandle` in
// production, without needing two different construction paths.
impl<T: EngineOps + ?Sized> EngineOps for &T {
    fn input(&self, notation: &str) -> Result<(), EngineError> {
        (**self).input(notation)
    }
    fn try_resize(&self, width: u16, height: u16) -> Result<(), EngineError> {
        (**self).try_resize(width, height)
    }
    fn try_resize_grid(&self, grid: u64, width: u16, height: u16) -> Result<(), EngineError> {
        (**self).try_resize_grid(grid, width, height)
    }
    fn paste(&self, text: &str) -> Result<(), EngineError> {
        (**self).paste(text)
    }
    fn input_mouse(
        &self,
        button: &str,
        action: &str,
        modifier: &str,
        grid: u64,
        row: u16,
        col: u16,
    ) -> Result<(), EngineError> {
        (**self).input_mouse(button, action, modifier, grid, row, col)
    }
    fn hold_option(&self, name: &str, value: &OptionValue) -> Result<(), EngineError> {
        (**self).hold_option(name, value)
    }
    fn release_option(&self, name: &str) -> Result<(), EngineError> {
        (**self).release_option(name)
    }
    fn hold_window_option(&self, name: &str, value: &OptionValue) -> Result<(), EngineError> {
        (**self).hold_window_option(name, value)
    }
    fn hold_notify(&self) -> Result<(), EngineError> {
        (**self).hold_notify()
    }
    fn raise_notice(&self, text: &str) -> Result<(), EngineError> {
        (**self).raise_notice(text)
    }
    fn ui_attach(
        &self,
        width: u16,
        height: u16,
        surfaces: &[Ext],
        stdin_relay: bool,
    ) -> Result<(), EngineError> {
        (**self).ui_attach(width, height, surfaces, stdin_relay)
    }
    fn reply(&self, token: ReplyToken, value: ReplyValue) -> Result<(), EngineError> {
        (**self).reply(token, value)
    }
    fn probe_default_hl(&self, generation: u64) -> Result<(), EngineError> {
        (**self).probe_default_hl(generation)
    }
    fn probe_accent_hl(&self, generation: u64) -> Result<(), EngineError> {
        (**self).probe_accent_hl(generation)
    }
    fn probe_swap_recovery(&self, generation: u64) -> Result<(), EngineError> {
        (**self).probe_swap_recovery(generation)
    }
    fn redraw(&self) -> Result<(), EngineError> {
        (**self).redraw()
    }
    fn detach(&self) -> Result<(), EngineError> {
        (**self).detach()
    }
    fn colorscheme(&self, name: &str) -> Result<(), EngineError> {
        (**self).colorscheme(name)
    }
    fn claim_stdout_tty(&self) -> Result<(), EngineError> {
        (**self).claim_stdout_tty()
    }
    fn ui_term_event(&self, sequence: &str) -> Result<(), EngineError> {
        (**self).ui_term_event(sequence)
    }
    fn register_mappings(&self, specs: &[MappingSpec], channel_id: u64) -> Result<(), EngineError> {
        (**self).register_mappings(specs, channel_id)
    }
    fn takeover(&self, steps: &[TakeoverStep]) -> Result<(), EngineError> {
        (**self).takeover(steps)
    }
    fn register_bridge(&self, channel_id: u64) -> Result<(), EngineError> {
        (**self).register_bridge(channel_id)
    }
    fn register_open_handoff(&self, image: bool, media: bool) -> Result<(), EngineError> {
        (**self).register_open_handoff(image, media)
    }
    fn restore_line_report(&self, armed: u64) -> Result<(), EngineError> {
        (**self).restore_line_report(armed)
    }
    fn register_clipboard(&self, channel_id: u64) -> Result<(), EngineError> {
        (**self).register_clipboard(channel_id)
    }
    fn list_buffers(&self, generation: u64) -> Result<(), EngineError> {
        (**self).list_buffers(generation)
    }
    fn flush_replay(
        &self,
        generation: u64,
        settle: Option<std::time::Duration>,
    ) -> Result<(), EngineError> {
        (**self).flush_replay(generation, settle)
    }
    fn replay_blocking(&self, generation: u64) -> Result<(), EngineError> {
        (**self).replay_blocking(generation)
    }
    fn open_native_window(
        &self,
        surface: NativeSurface,
        split: WinSplit,
        size: u16,
        generation: u64,
        enter: bool,
    ) -> Result<(), EngineError> {
        (**self).open_native_window(surface, split, size, generation, enter)
    }
    fn close_native_window(&self, win: u64) -> Result<(), EngineError> {
        (**self).close_native_window(win)
    }
    fn set_window_size(
        &self,
        generation: u64,
        win: u64,
        width: Option<u16>,
        height: Option<u16>,
    ) -> Result<(), EngineError> {
        (**self).set_window_size(generation, win, width, height)
    }
    fn spread_window_size(
        &self,
        generation: u64,
        win: u64,
        width: Option<u16>,
        height: Option<u16>,
    ) -> Result<(), EngineError> {
        (**self).spread_window_size(generation, win, width, height)
    }
    fn even_out_zoom(
        &self,
        generation: u64,
        sizes: &[(u64, Option<u16>, Option<u16>)],
    ) -> Result<(), EngineError> {
        (**self).even_out_zoom(generation, sizes)
    }
    fn zoom_window(
        &self,
        generation: u64,
        restore: bool,
        sizes: &[(u64, Option<u16>, Option<u16>)],
    ) -> Result<(), EngineError> {
        (**self).zoom_window(generation, restore, sizes)
    }
    fn forget_zoom(&self, win: u64) -> Result<(), EngineError> {
        (**self).forget_zoom(win)
    }
    fn forget_resize(&self, width: u16, height: u16) -> Result<(), EngineError> {
        (**self).forget_resize(width, height)
    }
    fn focus_previous_window(&self) -> Result<(), EngineError> {
        (**self).focus_previous_window()
    }
    fn confirm_window_leave(&self, seq: u64) -> Result<(), EngineError> {
        (**self).confirm_window_leave(seq)
    }
    fn move_window_to_tabpage(
        &self,
        win: u64,
        destination: view_core::msg::TabpageDestination,
    ) -> Result<(), EngineError> {
        (**self).move_window_to_tabpage(win, destination)
    }
    fn fit_window(&self, inset_cols: u16) -> Result<(), EngineError> {
        (**self).fit_window(inset_cols)
    }
    fn fit_entered(&self, inset_cols: u16) -> Result<(), EngineError> {
        (**self).fit_entered(inset_cols)
    }
    fn set_fit_active(&self, on: bool, inset_cols: u16) -> Result<(), EngineError> {
        (**self).set_fit_active(on, inset_cols)
    }
    fn preview_buffer_window(
        &self,
        path: &str,
        first_line: u64,
        line_count: u64,
        generation: u64,
    ) -> Result<(), EngineError> {
        (**self).preview_buffer_window(path, first_line, line_count, generation)
    }
    fn read_float_rows(&self, win: u64) -> Result<(), EngineError> {
        (**self).read_float_rows(win)
    }

    fn close_float(&self, win: u64) -> Result<(), EngineError> {
        (**self).close_float(win)
    }

    fn scan_floats(&self) -> Result<(), EngineError> {
        (**self).scan_floats()
    }

    fn set_ui_ext(&self, surface: &str, on: bool) -> Result<(), EngineError> {
        (**self).set_ui_ext(surface, on)
    }

    fn set_focus(&self, gained: bool) -> Result<(), EngineError> {
        (**self).set_focus(gained)
    }

    fn select_tab(&self, tab: u64) -> Result<(), EngineError> {
        (**self).select_tab(tab)
    }

    fn select_buffer(&self, buf: u64) -> Result<(), EngineError> {
        (**self).select_buffer(buf)
    }
    fn show_report(&self, lines: &[String]) -> Result<(), EngineError> {
        (**self).show_report(lines)
    }
    fn list_far_tree(&self, generation: u64, root: &str) -> Result<(), EngineError> {
        (**self).list_far_tree(generation, root)
    }
    fn far_git_status(&self, generation: u64, root: &str) -> Result<(), EngineError> {
        (**self).far_git_status(generation, root)
    }
    fn far_create_file(&self, generation: u64, root: &str, path: &str) -> Result<(), EngineError> {
        (**self).far_create_file(generation, root, path)
    }
    fn far_delete_file(&self, generation: u64, root: &str, path: &str) -> Result<(), EngineError> {
        (**self).far_delete_file(generation, root, path)
    }
    fn list_far_files(&self, generation: u64, root: &str) -> Result<(), EngineError> {
        (**self).list_far_files(generation, root)
    }
    fn far_grep(&self, generation: u64, root: &str, needle: &str) -> Result<(), EngineError> {
        (**self).far_grep(generation, root, needle)
    }
    fn far_preview_window(
        &self,
        generation: u64,
        path: &str,
        first_line: u64,
        line_count: u64,
    ) -> Result<(), EngineError> {
        (**self).far_preview_window(generation, path, first_line, line_count)
    }
    fn open_picked(
        &self,
        target: &view_core::native::picker::Picked,
        how: OpenIn,
        claimed: &[WinHandle],
        generation: u64,
    ) -> Result<(), EngineError> {
        (**self).open_picked(target, how, claimed, generation)
    }
    fn open_file_at(
        &self,
        path: &str,
        line: Option<u32>,
        open_target: ReviewOpenTarget,
        claimed: &[WinHandle],
        generation: u64,
    ) -> Result<(), EngineError> {
        (**self).open_file_at(path, line, open_target, claimed, generation)
    }
    fn rename_file(
        &self,
        old_path: &str,
        new_path: &str,
        generation: u64,
    ) -> Result<(), EngineError> {
        (**self).rename_file(old_path, new_path, generation)
    }
    fn tree_create_prompt(&self, generation: u64) -> Result<(), EngineError> {
        (**self).tree_create_prompt(generation)
    }
    fn tree_rename_prompt(
        &self,
        old_path: &str,
        current_name: &str,
        generation: u64,
    ) -> Result<(), EngineError> {
        (**self).tree_rename_prompt(old_path, current_name, generation)
    }
    fn tree_delete_confirm(&self, path: &str, generation: u64) -> Result<(), EngineError> {
        (**self).tree_delete_confirm(path, generation)
    }
    fn set_buf_text(
        &self,
        buf: BufferHandle,
        edits: &[TextEdit],
        undojoin: bool,
        expected_changedtick: Option<u64>,
    ) -> Result<BufWriteOutcome, EngineError> {
        (**self).set_buf_text(buf, edits, undojoin, expected_changedtick)
    }
    fn buf_attach(&self, buf: BufferHandle, generation: u64) -> Result<(), EngineError> {
        (**self).buf_attach(buf, generation)
    }
    fn buf_detach(&self, buf: BufferHandle) -> Result<(), EngineError> {
        (**self).buf_detach(buf)
    }
    fn review_show(
        &self,
        buf: BufferHandle,
        marks: &[HunkMark],
        cursor_row: u32,
        focus: bool,
        open_target: ReviewOpenTarget,
        keys: &[String],
    ) -> Result<(), EngineError> {
        (**self).review_show(buf, marks, cursor_row, focus, open_target, keys)
    }
    fn review_clear(&self, buf: BufferHandle, keys: &[String]) -> Result<(), EngineError> {
        (**self).review_clear(buf, keys)
    }
    fn review_refit(&self, buf: BufferHandle) -> Result<(), EngineError> {
        (**self).review_refit(buf)
    }
    fn load_hidden(
        &self,
        path: &str,
        generation: u64,
        rows: &[(u32, u32)],
    ) -> Result<(), EngineError> {
        (**self).load_hidden(path, generation, rows)
    }
    fn release_hidden(&self, path: &str) -> Result<(), EngineError> {
        (**self).release_hidden(path)
    }
    fn ai_fs_read(
        &self,
        request_id: u64,
        buf: BufferHandle,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<(), EngineError> {
        (**self).ai_fs_read(request_id, buf, line, limit)
    }
    fn ai_fs_write(
        &self,
        request_id: u64,
        buf: BufferHandle,
        lines: &[String],
        eol: bool,
        expected_changedtick: Option<u64>,
    ) -> Result<(), EngineError> {
        (**self).ai_fs_write(request_id, buf, lines, eol, expected_changedtick)
    }
    fn checktime(&self, request_id: u64, paths: &[String], force: bool) -> Result<(), EngineError> {
        (**self).checktime(request_id, paths, force)
    }
    fn checktime_shown(&self, request_id: u64) -> Result<(), EngineError> {
        (**self).checktime_shown(request_id)
    }
    fn read_current_buffer_text(&self) -> Result<CurrentBufferRead, EngineError> {
        (**self).read_current_buffer_text()
    }
    fn read_cursor_context(&self) -> Result<(CursorRead, Option<SelectionRead>), EngineError> {
        (**self).read_cursor_context()
    }
    fn read_diagnostic_entries(&self) -> Result<Vec<DiagnosticEntry>, EngineError> {
        (**self).read_diagnostic_entries()
    }
    fn read_quickfix_entries(&self) -> Result<Vec<QuickfixEntry>, EngineError> {
        (**self).read_quickfix_entries()
    }
}

/// Records every call `Executor::run` makes through [`EngineOps`] instead of
/// touching a real engine connection, so the executor's effect-to-call
/// mapping is provable without a live nvim. `pub(crate)` (not confined to
/// this module's own `mod tests`) so `startup`'s cutover tests can drive the
/// exact same fake through `runtime::dispatch` without a second, duplicate
/// implementation.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct FakeOps {
    pub(crate) calls: std::cell::RefCell<Vec<String>>,
    pub(crate) fail_next: std::cell::RefCell<bool>,
    /// Makes the next `set_buf_text` answer `BufferAdvanced` -- nvim
    /// refusing a write whose named tick the buffer has moved past, which
    /// is a routed message rather than a failure.
    pub(crate) refuse_next_write: std::cell::RefCell<bool>,
    /// Makes the next `set_buf_text` time out waiting for its answer.
    pub(crate) time_out_next_write: std::cell::RefCell<bool>,
    /// Fails `reply` and leaves every other call succeeding: the connection
    /// dying between a pass's last effect and the answer nvim is blocked
    /// on, which `fail_next` cannot express because it fails the pass from
    /// wherever it is set onwards.
    pub(crate) fail_reply: std::cell::RefCell<bool>,
}

#[cfg(test)]
impl FakeOps {
    fn record(&self, call: String) -> Result<(), EngineError> {
        self.calls.borrow_mut().push(call);
        if *self.fail_next.borrow() {
            Err(EngineError::Closed)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
impl EngineOps for FakeOps {
    fn input(&self, notation: &str) -> Result<(), EngineError> {
        self.record(format!("input({notation})"))
    }
    fn try_resize(&self, width: u16, height: u16) -> Result<(), EngineError> {
        self.record(format!("try_resize({width},{height})"))
    }
    fn try_resize_grid(&self, grid: u64, width: u16, height: u16) -> Result<(), EngineError> {
        self.record(format!("try_resize_grid({grid},{width},{height})"))
    }
    fn paste(&self, text: &str) -> Result<(), EngineError> {
        self.record(format!("paste({text})"))
    }
    fn input_mouse(
        &self,
        button: &str,
        action: &str,
        modifier: &str,
        grid: u64,
        row: u16,
        col: u16,
    ) -> Result<(), EngineError> {
        self.record(format!(
            "input_mouse({button},{action},{modifier},{grid},{row},{col})"
        ))
    }
    fn hold_option(&self, name: &str, value: &OptionValue) -> Result<(), EngineError> {
        self.record(format!("hold_option({name},{value:?})"))
    }
    fn release_option(&self, name: &str) -> Result<(), EngineError> {
        self.record(format!("release_option({name})"))
    }
    fn hold_window_option(&self, name: &str, value: &OptionValue) -> Result<(), EngineError> {
        self.record(format!("hold_window_option({name},{value:?})"))
    }
    fn hold_notify(&self) -> Result<(), EngineError> {
        self.record("hold_notify()".to_string())
    }
    fn raise_notice(&self, text: &str) -> Result<(), EngineError> {
        self.record(format!("raise_notice({text})"))
    }
    fn ui_attach(
        &self,
        width: u16,
        height: u16,
        surfaces: &[Ext],
        stdin_relay: bool,
    ) -> Result<(), EngineError> {
        let names: Vec<&str> = surfaces.iter().copied().map(Ext::as_str).collect();
        self.record(format!(
            "ui_attach({width},{height},{},{stdin_relay})",
            names.join("+")
        ))
    }
    fn reply(&self, token: ReplyToken, value: ReplyValue) -> Result<(), EngineError> {
        let call = format!("reply({},{value:?})", token.msgid);
        if *self.fail_reply.borrow() {
            self.calls.borrow_mut().push(call);
            return Err(EngineError::Closed);
        }
        self.record(call)
    }
    fn probe_default_hl(&self, generation: u64) -> Result<(), EngineError> {
        self.record(format!("probe_default_hl({generation})"))
    }
    fn probe_accent_hl(&self, generation: u64) -> Result<(), EngineError> {
        self.record(format!("probe_accent_hl({generation})"))
    }
    fn probe_swap_recovery(&self, generation: u64) -> Result<(), EngineError> {
        self.record(format!("probe_swap_recovery({generation})"))
    }
    fn redraw(&self) -> Result<(), EngineError> {
        self.record("redraw()".to_string())
    }
    fn detach(&self) -> Result<(), EngineError> {
        self.record("detach()".to_string())
    }
    fn colorscheme(&self, name: &str) -> Result<(), EngineError> {
        self.record(format!("colorscheme({name})"))
    }
    fn claim_stdout_tty(&self) -> Result<(), EngineError> {
        self.record("claim_stdout_tty()".to_string())
    }
    fn ui_term_event(&self, sequence: &str) -> Result<(), EngineError> {
        self.record(format!("ui_term_event({sequence:?})"))
    }
    fn takeover(&self, steps: &[TakeoverStep]) -> Result<(), EngineError> {
        // recorded step by step under the names the unbatched calls
        // recorded, so an assertion about what the takeover performs reads
        // the same whether or not it travelled as one message
        for step in steps {
            match step {
                TakeoverStep::HoldOption { name, value } => self.hold_option(name, value)?,
                TakeoverStep::HoldWindowOption { name, value } => {
                    self.hold_window_option(name, value)?;
                }
                TakeoverStep::HoldNotify => self.hold_notify()?,
                TakeoverStep::RegisterClipboard { channel_id } => {
                    self.register_clipboard(*channel_id)?;
                }
                TakeoverStep::RegisterMappings { specs, channel_id } => {
                    self.register_mappings(specs, *channel_id)?;
                }
            }
        }
        Ok(())
    }
    fn register_mappings(&self, specs: &[MappingSpec], channel_id: u64) -> Result<(), EngineError> {
        let keys: Vec<&str> = specs.iter().map(|s| s.lhs.as_ref()).collect();
        self.record(format!(
            "register_mappings({},{channel_id})",
            keys.join(" ")
        ))
    }
    fn register_bridge(&self, channel_id: u64) -> Result<(), EngineError> {
        self.record(format!("register_bridge({channel_id})"))
    }
    fn register_open_handoff(&self, image: bool, media: bool) -> Result<(), EngineError> {
        self.record(format!("register_open_handoff({image},{media})"))
    }
    fn restore_line_report(&self, armed: u64) -> Result<(), EngineError> {
        self.record(format!("restore_line_report({armed})"))
    }
    fn register_clipboard(&self, channel_id: u64) -> Result<(), EngineError> {
        self.record(format!("register_clipboard({channel_id})"))
    }
    fn list_buffers(&self, generation: u64) -> Result<(), EngineError> {
        self.record(format!("list_buffers({generation})"))
    }
    fn flush_replay(
        &self,
        generation: u64,
        settle: Option<std::time::Duration>,
    ) -> Result<(), EngineError> {
        self.record(format!("flush_replay({generation}, {settle:?})"))
    }
    fn replay_blocking(&self, generation: u64) -> Result<(), EngineError> {
        self.record(format!("replay_blocking({generation})"))
    }
    fn open_native_window(
        &self,
        surface: NativeSurface,
        split: WinSplit,
        size: u16,
        generation: u64,
        enter: bool,
    ) -> Result<(), EngineError> {
        self.record(format!(
            "open_native_window({},{},{size},{generation},{enter})",
            surface.id(),
            split.word()
        ))
    }
    fn close_native_window(&self, win: u64) -> Result<(), EngineError> {
        self.record(format!("close_native_window({win})"))
    }
    fn set_window_size(
        &self,
        generation: u64,
        win: u64,
        width: Option<u16>,
        height: Option<u16>,
    ) -> Result<(), EngineError> {
        self.record(format!(
            "set_window_size({generation},{win},{width:?},{height:?})"
        ))
    }
    fn spread_window_size(
        &self,
        generation: u64,
        win: u64,
        width: Option<u16>,
        height: Option<u16>,
    ) -> Result<(), EngineError> {
        self.record(format!(
            "spread_window_size({generation},{win},{width:?},{height:?})"
        ))
    }
    fn even_out_zoom(
        &self,
        generation: u64,
        sizes: &[(u64, Option<u16>, Option<u16>)],
    ) -> Result<(), EngineError> {
        self.record(format!("even_out_zoom({generation},{sizes:?})"))
    }
    fn zoom_window(
        &self,
        generation: u64,
        restore: bool,
        sizes: &[(u64, Option<u16>, Option<u16>)],
    ) -> Result<(), EngineError> {
        self.record(format!("zoom_window({generation},{restore},{sizes:?})"))
    }
    fn forget_zoom(&self, win: u64) -> Result<(), EngineError> {
        self.record(format!("forget_zoom({win})"))
    }
    fn forget_resize(&self, width: u16, height: u16) -> Result<(), EngineError> {
        self.record(format!("forget_resize({width},{height})"))
    }
    fn focus_previous_window(&self) -> Result<(), EngineError> {
        self.record("focus_previous_window()".to_string())
    }
    fn confirm_window_leave(&self, seq: u64) -> Result<(), EngineError> {
        self.record(format!("confirm_window_leave({seq})"))
    }
    fn move_window_to_tabpage(
        &self,
        win: u64,
        destination: view_core::msg::TabpageDestination,
    ) -> Result<(), EngineError> {
        self.record(format!("move_window_to_tabpage({win},{destination:?})"))
    }
    fn fit_window(&self, inset_cols: u16) -> Result<(), EngineError> {
        self.record(format!("fit_window({inset_cols})"))
    }
    fn fit_entered(&self, inset_cols: u16) -> Result<(), EngineError> {
        self.record(format!("fit_entered({inset_cols})"))
    }
    fn set_fit_active(&self, on: bool, inset_cols: u16) -> Result<(), EngineError> {
        self.record(format!("set_fit_active({on},{inset_cols})"))
    }
    fn preview_buffer_window(
        &self,
        path: &str,
        first_line: u64,
        line_count: u64,
        generation: u64,
    ) -> Result<(), EngineError> {
        self.record(format!(
            "preview_buffer_window({path},{first_line},{line_count},{generation})"
        ))
    }
    fn read_float_rows(&self, win: u64) -> Result<(), EngineError> {
        self.record(format!("read_float_rows({win})"))
    }

    fn close_float(&self, win: u64) -> Result<(), EngineError> {
        self.record(format!("close_float({win})"))
    }
    fn scan_floats(&self) -> Result<(), EngineError> {
        self.record("scan_floats()".to_string())
    }
    fn set_ui_ext(&self, surface: &str, on: bool) -> Result<(), EngineError> {
        self.record(format!("set_ui_ext({surface},{on})"))
    }
    fn set_focus(&self, gained: bool) -> Result<(), EngineError> {
        self.record(format!("set_focus({gained})"))
    }
    fn select_tab(&self, tab: u64) -> Result<(), EngineError> {
        self.record(format!("select_tab({tab})"))
    }
    fn select_buffer(&self, buf: u64) -> Result<(), EngineError> {
        self.record(format!("select_buffer({buf})"))
    }
    fn show_report(&self, lines: &[String]) -> Result<(), EngineError> {
        self.record(format!("show_report({})", lines.len()))
    }
    fn list_far_tree(&self, generation: u64, root: &str) -> Result<(), EngineError> {
        self.record(format!("list_far_tree({generation},{root})"))
    }
    fn far_git_status(&self, generation: u64, root: &str) -> Result<(), EngineError> {
        self.record(format!("far_git_status({generation},{root})"))
    }
    fn far_create_file(&self, generation: u64, root: &str, path: &str) -> Result<(), EngineError> {
        self.record(format!("far_create_file({generation},{root},{path})"))
    }
    fn far_delete_file(&self, generation: u64, root: &str, path: &str) -> Result<(), EngineError> {
        self.record(format!("far_delete_file({generation},{root},{path})"))
    }
    fn list_far_files(&self, generation: u64, root: &str) -> Result<(), EngineError> {
        self.record(format!("list_far_files({generation},{root})"))
    }
    fn far_grep(&self, generation: u64, root: &str, needle: &str) -> Result<(), EngineError> {
        self.record(format!("far_grep({generation},{root},{needle})"))
    }
    fn far_preview_window(
        &self,
        generation: u64,
        path: &str,
        first_line: u64,
        line_count: u64,
    ) -> Result<(), EngineError> {
        self.record(format!(
            "far_preview_window({generation},{path},{first_line},{line_count})"
        ))
    }
    fn open_picked(
        &self,
        target: &view_core::native::picker::Picked,
        how: OpenIn,
        claimed: &[WinHandle],
        generation: u64,
    ) -> Result<(), EngineError> {
        self.record(format!(
            "open_picked({target:?},{how:?},{claimed:?},{generation})"
        ))
    }
    fn open_file_at(
        &self,
        path: &str,
        line: Option<u32>,
        open_target: ReviewOpenTarget,
        claimed: &[WinHandle],
        generation: u64,
    ) -> Result<(), EngineError> {
        if let Some(reason) = view_engine::nvim_api::hidden_path_refusal(path) {
            return Err(EngineError::UnusablePath {
                path: path.to_owned(),
                reason,
            });
        }
        self.record(format!(
            "open_file_at({path},{line:?},{open_target:?},{claimed:?},{generation})"
        ))
    }
    fn rename_file(
        &self,
        old_path: &str,
        new_path: &str,
        generation: u64,
    ) -> Result<(), EngineError> {
        self.record(format!("rename_file({old_path},{new_path},{generation})"))
    }
    fn tree_create_prompt(&self, generation: u64) -> Result<(), EngineError> {
        self.record(format!("tree_create_prompt({generation})"))
    }
    fn tree_rename_prompt(
        &self,
        old_path: &str,
        current_name: &str,
        generation: u64,
    ) -> Result<(), EngineError> {
        self.record(format!(
            "tree_rename_prompt({old_path},{current_name},{generation})"
        ))
    }
    fn tree_delete_confirm(&self, path: &str, generation: u64) -> Result<(), EngineError> {
        self.record(format!("tree_delete_confirm({path},{generation})"))
    }
    fn set_buf_text(
        &self,
        buf: BufferHandle,
        edits: &[TextEdit],
        undojoin: bool,
        expected_changedtick: Option<u64>,
    ) -> Result<BufWriteOutcome, EngineError> {
        self.record(format!(
            "set_buf_text({},{},{undojoin},{expected_changedtick:?})",
            buf.0,
            edits.len()
        ))?;
        if *self.time_out_next_write.borrow() {
            return Err(EngineError::Timeout {
                method: "nvim_exec_lua".to_owned(),
                timeout: std::time::Duration::from_secs(1),
            });
        }
        if *self.refuse_next_write.borrow() {
            Ok(BufWriteOutcome::BufferAdvanced)
        } else {
            Ok(BufWriteOutcome::Applied { changedtick: 0 })
        }
    }
    fn buf_attach(&self, buf: BufferHandle, generation: u64) -> Result<(), EngineError> {
        self.record(format!("buf_attach({},{generation})", buf.0))
    }
    fn buf_detach(&self, buf: BufferHandle) -> Result<(), EngineError> {
        self.record(format!("buf_detach({})", buf.0))
    }
    fn review_show(
        &self,
        buf: BufferHandle,
        marks: &[HunkMark],
        cursor_row: u32,
        focus: bool,
        open_target: ReviewOpenTarget,
        _keys: &[String],
    ) -> Result<(), EngineError> {
        self.record(format!(
            "review_show({},{},{cursor_row},{focus},{open_target:?})",
            buf.0,
            marks.len()
        ))
    }
    fn review_clear(&self, buf: BufferHandle, _keys: &[String]) -> Result<(), EngineError> {
        self.record(format!("review_clear({})", buf.0))
    }
    fn review_refit(&self, buf: BufferHandle) -> Result<(), EngineError> {
        self.record(format!("review_refit({})", buf.0))
    }
    fn load_hidden(
        &self,
        path: &str,
        generation: u64,
        _rows: &[(u32, u32)],
    ) -> Result<(), EngineError> {
        if let Some(reason) = view_engine::nvim_api::hidden_path_refusal(path) {
            return Err(EngineError::UnusablePath {
                path: path.to_owned(),
                reason,
            });
        }
        self.record(format!("load_hidden({path},{generation})"))
    }
    fn release_hidden(&self, path: &str) -> Result<(), EngineError> {
        self.record(format!("release_hidden({path})"))
    }
    fn ai_fs_read(
        &self,
        request_id: u64,
        buf: BufferHandle,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<(), EngineError> {
        self.record(format!(
            "ai_fs_read({request_id},{},{line:?},{limit:?})",
            buf.0
        ))
    }
    fn ai_fs_write(
        &self,
        request_id: u64,
        buf: BufferHandle,
        lines: &[String],
        eol: bool,
        expected_changedtick: Option<u64>,
    ) -> Result<(), EngineError> {
        self.record(format!(
            "ai_fs_write({request_id},{},{},{eol},{})",
            buf.0,
            lines.len(),
            expected_changedtick.map_or_else(|| "none".to_owned(), |tick| tick.to_string())
        ))
    }
    fn checktime(&self, request_id: u64, paths: &[String], force: bool) -> Result<(), EngineError> {
        self.record(format!(
            "checktime({request_id},{},{force})",
            paths.join("|")
        ))
    }
    fn checktime_shown(&self, request_id: u64) -> Result<(), EngineError> {
        self.record(format!("checktime_shown({request_id})"))
    }
    fn read_current_buffer_text(&self) -> Result<CurrentBufferRead, EngineError> {
        self.record("read_current_buffer_text()".to_string())
            .map(|()| CurrentBufferRead::new(std::path::PathBuf::new(), String::new()))
    }
    fn read_cursor_context(&self) -> Result<(CursorRead, Option<SelectionRead>), EngineError> {
        self.record("read_cursor_context()".to_string())
            .map(|()| (CursorRead::new(0, 0), None))
    }
    fn read_diagnostic_entries(&self) -> Result<Vec<DiagnosticEntry>, EngineError> {
        self.record("read_diagnostic_entries()".to_string())
            .map(|()| Vec::new())
    }
    fn read_quickfix_entries(&self) -> Result<Vec<QuickfixEntry>, EngineError> {
        self.record("read_quickfix_entries()".to_string())
            .map(|()| Vec::new())
    }
}

/// A `Send`-capable [`EngineOps`] fixture whose four `read_*` methods sleep
/// `delay` before returning a trivial default, everything else returning
/// `Ok(())` immediately -- the seam an off-loop-property test blocks on to
/// prove a caller genuinely returns before the read finishes, rather than
/// merely finishing fast because the read itself was fast.
///
/// [`FakeOps`] cannot serve this: its `RefCell` call log makes it neither
/// `Send` nor safely `Clone`-shareable across threads, which
/// `ai_context_worker::spawn`'s `E: EngineOps + Clone + Send + 'static`
/// bound requires. `SlowOps` carries no call log at all -- a plain `Clone`,
/// `Copy`-able `Duration` -- because the property under test is purely
/// timing (does the caller return before the read resolves), not which
/// calls were made.
#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) struct SlowOps {
    delay: std::time::Duration,
}

#[cfg(test)]
impl SlowOps {
    /// A fixture whose reads block for `delay` before returning.
    pub(crate) fn new(delay: std::time::Duration) -> Self {
        Self { delay }
    }
}

#[cfg(test)]
impl EngineOps for SlowOps {
    fn input(&self, _notation: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn try_resize(&self, _width: u16, _height: u16) -> Result<(), EngineError> {
        Ok(())
    }
    fn try_resize_grid(&self, _grid: u64, _width: u16, _height: u16) -> Result<(), EngineError> {
        Ok(())
    }
    fn paste(&self, _text: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn input_mouse(
        &self,
        _button: &str,
        _action: &str,
        _modifier: &str,
        _grid: u64,
        _row: u16,
        _col: u16,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn hold_option(&self, _name: &str, _value: &OptionValue) -> Result<(), EngineError> {
        Ok(())
    }
    fn release_option(&self, _name: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn hold_window_option(&self, _name: &str, _value: &OptionValue) -> Result<(), EngineError> {
        Ok(())
    }
    fn hold_notify(&self) -> Result<(), EngineError> {
        Ok(())
    }
    fn raise_notice(&self, _text: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn ui_attach(
        &self,
        _width: u16,
        _height: u16,
        _surfaces: &[Ext],
        _stdin_relay: bool,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn reply(&self, _token: ReplyToken, _value: ReplyValue) -> Result<(), EngineError> {
        Ok(())
    }
    fn probe_default_hl(&self, _generation: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn probe_accent_hl(&self, _generation: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn probe_swap_recovery(&self, _generation: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn redraw(&self) -> Result<(), EngineError> {
        Ok(())
    }
    fn detach(&self) -> Result<(), EngineError> {
        Ok(())
    }
    fn colorscheme(&self, _name: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn claim_stdout_tty(&self) -> Result<(), EngineError> {
        Ok(())
    }
    fn ui_term_event(&self, _sequence: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn takeover(&self, _steps: &[TakeoverStep]) -> Result<(), EngineError> {
        Ok(())
    }
    fn register_mappings(
        &self,
        _specs: &[MappingSpec],
        _channel_id: u64,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn register_bridge(&self, _channel_id: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn register_open_handoff(&self, _image: bool, _media: bool) -> Result<(), EngineError> {
        Ok(())
    }
    fn restore_line_report(&self, _armed: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn register_clipboard(&self, _channel_id: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn list_buffers(&self, _generation: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn flush_replay(
        &self,
        _generation: u64,
        _settle: Option<std::time::Duration>,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn replay_blocking(&self, _generation: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn open_native_window(
        &self,
        _surface: NativeSurface,
        _split: WinSplit,
        _size: u16,
        _generation: u64,
        _enter: bool,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn close_native_window(&self, _win: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn set_window_size(
        &self,
        _generation: u64,
        _win: u64,
        _width: Option<u16>,
        _height: Option<u16>,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn spread_window_size(
        &self,
        _generation: u64,
        _win: u64,
        _width: Option<u16>,
        _height: Option<u16>,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn even_out_zoom(
        &self,
        _generation: u64,
        _sizes: &[(u64, Option<u16>, Option<u16>)],
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn zoom_window(
        &self,
        _generation: u64,
        _restore: bool,
        _sizes: &[(u64, Option<u16>, Option<u16>)],
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn forget_zoom(&self, _win: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn forget_resize(&self, _width: u16, _height: u16) -> Result<(), EngineError> {
        Ok(())
    }
    fn focus_previous_window(&self) -> Result<(), EngineError> {
        Ok(())
    }
    fn confirm_window_leave(&self, _seq: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn move_window_to_tabpage(
        &self,
        _win: u64,
        _destination: view_core::msg::TabpageDestination,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn fit_window(&self, _inset_cols: u16) -> Result<(), EngineError> {
        Ok(())
    }
    fn fit_entered(&self, _inset_cols: u16) -> Result<(), EngineError> {
        Ok(())
    }
    fn set_fit_active(&self, _on: bool, _inset_cols: u16) -> Result<(), EngineError> {
        Ok(())
    }
    fn preview_buffer_window(
        &self,
        _path: &str,
        _first_line: u64,
        _line_count: u64,
        _generation: u64,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn read_float_rows(&self, _win: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn close_float(&self, _win: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn scan_floats(&self) -> Result<(), EngineError> {
        Ok(())
    }
    fn set_ui_ext(&self, _surface: &str, _on: bool) -> Result<(), EngineError> {
        Ok(())
    }
    fn set_focus(&self, _gained: bool) -> Result<(), EngineError> {
        Ok(())
    }
    fn select_tab(&self, _tab: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn select_buffer(&self, _buf: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn show_report(&self, _lines: &[String]) -> Result<(), EngineError> {
        Ok(())
    }
    fn list_far_tree(&self, _generation: u64, _root: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn list_far_files(&self, _generation: u64, _root: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn far_grep(&self, _generation: u64, _root: &str, _needle: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn far_preview_window(
        &self,
        _generation: u64,
        _path: &str,
        _first_line: u64,
        _line_count: u64,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn far_git_status(&self, _generation: u64, _root: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn far_create_file(
        &self,
        _generation: u64,
        _root: &str,
        _path: &str,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn far_delete_file(
        &self,
        _generation: u64,
        _root: &str,
        _path: &str,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn open_picked(
        &self,
        _target: &view_core::native::picker::Picked,
        _how: OpenIn,
        _claimed: &[WinHandle],
        _generation: u64,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn open_file_at(
        &self,
        _path: &str,
        _line: Option<u32>,
        _open_target: ReviewOpenTarget,
        _claimed: &[WinHandle],
        _generation: u64,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn rename_file(
        &self,
        _old_path: &str,
        _new_path: &str,
        _generation: u64,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn tree_create_prompt(&self, _generation: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn tree_rename_prompt(
        &self,
        _old_path: &str,
        _current_name: &str,
        _generation: u64,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn tree_delete_confirm(&self, _path: &str, _generation: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn set_buf_text(
        &self,
        _buf: BufferHandle,
        _edits: &[TextEdit],
        _undojoin: bool,
        _expected_changedtick: Option<u64>,
    ) -> Result<BufWriteOutcome, EngineError> {
        Ok(BufWriteOutcome::Applied { changedtick: 0 })
    }
    fn buf_attach(&self, _buf: BufferHandle, _generation: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn buf_detach(&self, _buf: BufferHandle) -> Result<(), EngineError> {
        Ok(())
    }
    fn review_show(
        &self,
        _buf: BufferHandle,
        _marks: &[HunkMark],
        _cursor_row: u32,
        _focus: bool,
        _open_target: ReviewOpenTarget,
        _keys: &[String],
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn review_clear(&self, _buf: BufferHandle, _keys: &[String]) -> Result<(), EngineError> {
        Ok(())
    }
    fn review_refit(&self, _buf: BufferHandle) -> Result<(), EngineError> {
        Ok(())
    }
    fn load_hidden(
        &self,
        _path: &str,
        _generation: u64,
        _rows: &[(u32, u32)],
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn release_hidden(&self, _path: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn ai_fs_read(
        &self,
        _request_id: u64,
        _buf: BufferHandle,
        _line: Option<u32>,
        _limit: Option<u32>,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn ai_fs_write(
        &self,
        _request_id: u64,
        _buf: BufferHandle,
        _lines: &[String],
        _eol: bool,
        _expected_changedtick: Option<u64>,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn checktime(
        &self,
        _request_id: u64,
        _paths: &[String],
        _force: bool,
    ) -> Result<(), EngineError> {
        Ok(())
    }
    fn checktime_shown(&self, _request_id: u64) -> Result<(), EngineError> {
        Ok(())
    }
    fn read_current_buffer_text(&self) -> Result<CurrentBufferRead, EngineError> {
        std::thread::sleep(self.delay);
        Ok(CurrentBufferRead::new(
            std::path::PathBuf::new(),
            String::new(),
        ))
    }
    fn read_cursor_context(&self) -> Result<(CursorRead, Option<SelectionRead>), EngineError> {
        std::thread::sleep(self.delay);
        Ok((CursorRead::new(0, 0), None))
    }
    fn read_diagnostic_entries(&self) -> Result<Vec<DiagnosticEntry>, EngineError> {
        std::thread::sleep(self.delay);
        Ok(Vec::new())
    }
    fn read_quickfix_entries(&self) -> Result<Vec<QuickfixEntry>, EngineError> {
        std::thread::sleep(self.delay);
        Ok(Vec::new())
    }
}
