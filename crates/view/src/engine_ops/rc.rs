//! [`EngineOps`] over an `Rc`.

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
use view_engine::handle::EngineError;
use view_engine::nvim_api::BufWriteOutcome;

use super::EngineOps;

/// The same delegation as the `&T` blanket, over `Rc` instead of a
/// borrow: generic code written against `E: EngineOps + Clone`
/// (`ai_context_worker::OpsRoute`) can wrap any single-owner fake in an
/// `Rc` to get a cheap, state-sharing `Clone` for it, without that fake
/// having to give up its own single-owner `Clone` contract (see
/// `FakeOps`'s own doc) or this trait growing a duplicate implementation
/// for every type that only ever needs sharing in a test.
impl<T: EngineOps + ?Sized> EngineOps for std::rc::Rc<T> {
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
