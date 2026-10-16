//! Live-nvim proof of the keys view sends for a chord typed behind a held
//! `<C-w>` prefix: the chord alone, the prefix dropped. nvim runs the
//! chord's own mapping with no error and no bell, where the same chord
//! after the prefix is read as the window command's follower.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::mpsc::{self, Receiver};
use view_core::msg::Msg;
use view_engine::damage::{DamagePump, SinkCutover};
use view_engine::process::{Engine, EngineConfig};
use view_engine::ui_events::UiEvent;

/// A live nvim with four windows, the cursor in the first, `<M-f>`
/// counting its hits and `belloff` empty so a bell reaches the UI.
struct Session {
    engine: Engine,
    rx: Receiver<Msg>,
    pump: DamagePump,
    _cutover: SinkCutover,
    bells: usize,
    settles: u32,
}

impl Session {
    fn four_windows_with_a_mapped_chord() -> Self {
        let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
        let (tx, rx) = mpsc::sync_channel(64);
        let (pump, cutover) = engine.start_pump(tx);
        engine
            .handle
            .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
            .unwrap();
        let mut session = Self {
            engine,
            rx,
            pump,
            _cutover: cutover,
            bells: 0,
            settles: 0,
        };
        for cmd in [
            ":split",
            ":split",
            ":vsplit",
            ":1wincmd w",
            ":set belloff=",
            ":let g:settled = 0",
            ":let g:hits = 0",
            ":nnoremap <M-f> <Cmd>let g:hits += 1<CR>",
            ":let v:errmsg = ''",
        ] {
            session.engine.handle.command(cmd).unwrap();
            session.drain();
        }
        session.send(&[]);
        session.bells = 0;
        session
    }

    /// Takes every redraw nvim has sent, counting its `bell` events.
    fn drain(&mut self) {
        while self.rx.try_recv().is_ok() {}
        self.bells += self
            .pump
            .take_damage()
            .iter()
            .filter(|event| matches!(event, UiEvent::Unknown { name } if name == "bell"))
            .count();
    }

    /// Sends `keys` one `nvim_input` each, the way the key path does, and
    /// returns once nvim has read every one of them and drawn what they
    /// caused.
    fn send(&mut self, keys: &[&str]) {
        self.settles += 1;
        let settled = self.settles.to_string();
        let handle = &self.engine.handle;
        for key in keys {
            handle.input(key).unwrap();
        }
        handle
            .input(&format!("<Cmd>let g:settled = {settled}<CR>"))
            .unwrap();
        let deadline = common::rpc_poll_deadline();
        while self.eval("g:settled") != settled {
            assert!(
                std::time::Instant::now() < deadline,
                "nvim never read {keys:?}"
            );
            self.drain();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        self.drain();
    }

    fn eval(&self, expr: &str) -> String {
        self.engine.handle.eval_str(expr).unwrap()
    }
}

/// The chord sent alone, as view sends it once the held prefix is dropped,
/// runs its mapping once, raises no error, rings no bell and leaves the
/// windows as they were. The two controls show what the drop avoids: the
/// chord straight behind `<C-w>3` never reaches its mapping, and the bell
/// a cancelled `<C-w>g` rings is one this session sees.
#[test]
fn a_chord_with_its_window_prefix_dropped_runs_its_mapping() {
    let mut session = Session::four_windows_with_a_mapped_chord();
    session.send(&["<M-f>"]);
    assert_eq!(session.eval("g:hits"), "1", "the mapping ran");
    assert_eq!(session.eval("v:errmsg"), "", "an error was raised");
    assert_eq!(session.bells, 0, "the chord rang the bell");
    assert_eq!(session.eval("winnr('$')"), "4", "windows changed");
    assert_eq!(session.eval("winnr()"), "1", "the cursor moved");

    let mut prefixed = Session::four_windows_with_a_mapped_chord();
    prefixed.send(&["<C-w>", "3", "<M-f>"]);
    assert_eq!(
        prefixed.eval("g:hits"),
        "0",
        "the chord behind the prefix ran the mapping, so this test cannot tell the two apart"
    );

    let mut cancelled_g = Session::four_windows_with_a_mapped_chord();
    cancelled_g.send(&["<C-w>", "g", "<Esc>"]);
    assert!(
        cancelled_g.bells > 0,
        "a cancelled <C-w>g rang no bell this session saw, so a bell count of 0 proves nothing"
    );
}
